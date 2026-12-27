pub mod gl_surface;
pub mod mpv_engine;
pub mod mpv_ffi;
pub mod widget;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use tokio::sync::mpsc;
use yt_core::innertube::default_thumb;
use yt_core::json::{format_duration, is_valid_video_id, now_unix};
use yt_core::transcript::build_timedtext_url;
use yt_core::{
    StreamFormat, StreamInfo, StreamSource, VideoItem, WatchInfo, WatchtimeSession, fmt_class,
    hls_audio_choice, pick_formats,
};
use yt_services::{SponsorSegment, new_sb_user_id, sponsor_category_name};
use yt_store::downloads::DownloadStatus;
use yt_store::{Settings, Store, settings_to_format_prefs};

use crate::i18n::tr;
use crate::image_cache::ImageCache;
use crate::state::{
    ActiveMedia, AppEvent, AppServices, AuthState, NavState, OfflineEntryMeta, QueueState, Route,
};
use crate::theme::{Palette, UI_SCALE_STEPS, apply_theme};

use self::gl_surface::MpvSurface;
use self::mpv_engine::{
    LoadMediaRequest, MpvEngine, MpvSnapshot, TIME_REPAINT_1HZ, TIME_REPAINT_4HZ, TIME_REPAINT_NONE,
};

pub const SPEED_OPTIONS: &[f64] = &[0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];

pub const TRANSLATE_LANGS: &[(&str, &str)] = &[
    ("en", "English"),
    ("vi", "Tiếng Việt"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("zh-Hans", "中文 (简体)"),
    ("es", "Español"),
    ("fr", "Français"),
    ("de", "Deutsch"),
];

const CONTROLS_HIDE_DELAY: Duration = Duration::from_millis(2500);
const OSD_DURATION: Duration = Duration::from_millis(900);
const SB_TOAST_DURATION: Duration = Duration::from_secs(6);
const SB_VOTE_STATUS_DURATION: Duration = Duration::from_secs(3);
const PROGRESS_SAVE_INTERVAL: Duration = Duration::from_secs(4);
const STABLE_PLAYBACK_RESET: Duration = Duration::from_secs(30);
const SINGLE_CLICK_DELAY: Duration = Duration::from_millis(185);
const UPNEXT_COUNTDOWN_SECS: u8 = 5;
const MPV_IDLE_TEARDOWN_DELAY: Duration = Duration::from_secs(4);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CaptionEntry {
    pub name: String,
    pub lang: String,
    pub auto: bool,
    pub base_url: String,
    pub is_translatable: bool,
    pub proxy_url: String,
}

#[derive(Clone, Debug)]
pub(crate) struct PlaybackStats {
    pub mode_label: String,
    pub source_label: String,
    pub resolution_label: String,
    pub codecs_label: String,
}

#[derive(Clone, Debug)]
pub(crate) struct SbSkipToast {
    pub uuid: String,
    pub category_name: String,
    pub from_secs: f64,
    pub created_at: Instant,
    pub vote_status: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct UpNextCountdown {
    pub video: VideoItem,
    pub started_at: Instant,
    pub total_secs: u8,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct StageSwipeState {
    pub start_pos: egui::Pos2,
    pub start_time: f64,
    pub current_delta: f64,
    pub active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum SleepTimerPreset {
    #[default]
    Off,
    Mins15,
    Mins30,
    Mins45,
    Mins60,
    EndOfVideo,
}

enum WatchtimeEvent {
    Progress { secs: f64, dur: f64, playing: bool },
    Finish { secs: f64 },
}

enum PlayerInternalEvent {
    SbVoteResult { uuid: String, msg: String },
    SbSubmitResult { epoch: u64, ok: bool, msg: String },
}

struct OnlinePlaybackTarget {
    video_url: String,
    audio_url: Option<String>,
    mode_label: &'static str,
    resolution_label: String,
    codecs_label: String,
}

pub(crate) type OfflineFallback = (
    VideoItem,
    PathBuf,
    bool,
    Option<(PathBuf, String)>,
    Vec<(VideoItem, OfflineEntryMeta)>,
);

pub struct PlayerController {
    // Field drop order matters: surface holds render_ctx referencing engine's mpv_handle.
    pub(crate) surface: Option<MpvSurface>,
    engine: Option<MpvEngine>,
    mpv_init_error: Option<String>,
    lazy_gl: Option<Arc<eframe::glow::Context>>,
    lazy_get_proc_address: Option<gl_surface::GlProcLoader>,
    mpv_idle_since: Option<Instant>,
    pending_mpv_teardown: bool,
    snap: Arc<MpvSnapshot>,
    snap_gen: u64,
    video_visible: bool,

    last_loaded_key: (u64, u64),
    load_gen: u64,
    last_eof_seq: u64,
    last_error_seq: u64,
    last_load_req: Option<LoadMediaRequest>,

    pub(crate) loading: bool,
    pub(crate) playback_error: Option<String>,
    pub(crate) playback_stats: Option<PlaybackStats>,
    pub(crate) offline_mode: bool,
    current_video_id: String,

    quality_options: Vec<u32>,
    selected_quality: u32,
    audio_options: Vec<String>,
    selected_audio: Option<String>,
    pub(crate) captions: Vec<CaptionEntry>,
    selected_caption: Option<usize>,
    last_caption: Option<usize>,
    translate_lang: Option<String>,
    selected_speed: f64,
    volume: f64,
    muted: bool,

    pub(crate) storyboard_sheets: Vec<String>,
    storyboard_registered: bool,

    failed_sources: Vec<StreamSource>,
    same_source_refreshed: bool,
    ever_loaded_current: bool,
    tried_full_refresh_reset: bool,
    force_skip_hls: bool,
    fallback_codec_override: Option<String>,
    fallback_in_flight: bool,
    fallback_epoch: u64,
    fallback_track_gen: u64,
    track_switch_gen: u64,
    pending_net_refresh: bool,
    playing_since: Option<Instant>,

    last_progress_save: Option<Instant>,
    last_saved_pos: f64,
    wt_tx: Option<mpsc::UnboundedSender<WatchtimeEvent>>,
    wt_video_id: Option<String>,
    wt_last_sent: Option<Instant>,
    wt_last_playing: bool,

    sb_skipped_uuids: HashSet<String>,
    sb_unmuted_uuids: HashSet<String>,
    sb_muted_active: bool,
    sb_active_mute_uuid: Option<String>,
    sb_user_muted_before: bool,
    pub(crate) sb_toast: Option<SbSkipToast>,
    pub(crate) sb_manual_vote_status: Option<(String, String, Instant)>,
    pub(crate) sb_submit_open: bool,
    pub(crate) sb_mark_start: Option<f64>,
    pub(crate) sb_mark_end: Option<f64>,
    pub(crate) sb_submit_cat: String,
    pub(crate) sb_submitting: bool,
    pub(crate) sb_submit_msg: Option<(bool, String)>,

    pub(crate) sleep_timer_end: Option<i64>,
    pub(crate) sleep_timer_end_of_video: bool,
    pub(crate) sleep_preset: SleepTimerPreset,

    pub(crate) upnext_countdown: Option<UpNextCountdown>,
    pub(crate) osd: Option<(String, Instant)>,

    pub(crate) controls_last_active: Instant,
    pub(crate) controls_visible: bool,
    pub(crate) show_settings: bool,
    pub(crate) show_stats: bool,
    pub(crate) show_shortcuts: bool,
    pub(crate) scrub_frac: Option<f64>,
    pub(crate) hover_frac: Option<f64>,
    pub(crate) stage_swipe: Option<StageSwipeState>,
    pub(crate) last_stage_swipe_at: Option<Instant>,
    pub(crate) pending_single_click: Option<Instant>,

    shorts_nav_delta: i32,
    shorts_double_clicked: bool,
    pre_pip_size: Option<(u32, u32)>,
    last_caption_style: (u32, u32),
    last_hwdec: bool,
    last_codec_pref: String,
}

impl PlayerController {
    pub fn new(cc: &eframe::CreationContext<'_>, settings: &Settings) -> Self {
        let init_vol = settings.volume.clamp(0.0, 100.0);
        let init_speed = settings.default_speed.clamp(0.25, 3.0);
        let snap = MpvSnapshot {
            volume: init_vol,
            speed: init_speed,
            paused: true,
            core_idle: true,
            ..MpvSnapshot::default()
        };

        Self {
            surface: None,
            engine: None,
            mpv_init_error: None,
            lazy_gl: cc.gl.clone(),
            lazy_get_proc_address: cc.get_proc_address.clone(),
            mpv_idle_since: None,
            pending_mpv_teardown: false,
            snap: Arc::new(snap),
            snap_gen: 0,
            video_visible: true,
            last_loaded_key: (0, 0),
            load_gen: 0,
            last_eof_seq: 0,
            last_error_seq: 0,
            last_load_req: None,
            loading: false,
            playback_error: None,
            playback_stats: None,
            offline_mode: false,
            current_video_id: String::new(),
            quality_options: Vec::new(),
            selected_quality: settings.default_quality,
            audio_options: Vec::new(),
            selected_audio: None,
            captions: Vec::new(),
            selected_caption: None,
            last_caption: None,
            translate_lang: None,
            selected_speed: init_speed,
            volume: init_vol,
            muted: false,
            storyboard_sheets: Vec::new(),
            storyboard_registered: false,
            failed_sources: Vec::new(),
            same_source_refreshed: false,
            ever_loaded_current: false,
            tried_full_refresh_reset: false,
            force_skip_hls: false,
            fallback_codec_override: None,
            fallback_in_flight: false,
            fallback_epoch: 0,
            fallback_track_gen: 0,
            track_switch_gen: 0,
            pending_net_refresh: false,
            playing_since: None,
            last_progress_save: None,
            last_saved_pos: 0.0,
            wt_tx: None,
            wt_video_id: None,
            wt_last_sent: None,
            wt_last_playing: false,
            sb_skipped_uuids: HashSet::new(),
            sb_unmuted_uuids: HashSet::new(),
            sb_muted_active: false,
            sb_active_mute_uuid: None,
            sb_user_muted_before: false,
            sb_toast: None,
            sb_manual_vote_status: None,
            sb_submit_open: false,
            sb_mark_start: None,
            sb_mark_end: None,
            sb_submit_cat: "sponsor".to_string(),
            sb_submitting: false,
            sb_submit_msg: None,
            sleep_timer_end: None,
            sleep_timer_end_of_video: false,
            sleep_preset: SleepTimerPreset::Off,
            upnext_countdown: None,
            osd: None,
            controls_last_active: Instant::now(),
            controls_visible: true,
            show_settings: false,
            show_stats: false,
            show_shortcuts: false,
            scrub_frac: None,
            hover_frac: None,
            stage_swipe: None,
            last_stage_swipe_at: None,
            pending_single_click: None,
            shorts_nav_delta: 0,
            shorts_double_clicked: false,
            pre_pip_size: None,
            last_caption_style: (settings.caption_font_size, settings.caption_bg_opacity),
            last_hwdec: settings.hardware_acceleration,
            last_codec_pref: settings.codec_pref.clone(),
        }
    }

    pub fn mpv_error(&self) -> Option<&str> {
        self.mpv_init_error.as_deref()
    }

    pub fn snapshot(&self) -> &MpvSnapshot {
        &self.snap
    }

    pub fn set_video_visible(&mut self, visible: bool) {
        self.video_visible = visible;
        if let Some(surface) = &self.surface {
            surface.set_video_visible(visible);
        }
    }

    pub(crate) fn paint_surface_video(
        &mut self,
        ui: &mut egui::Ui,
        frame: &mut eframe::Frame,
        rect: egui::Rect,
        corner_radius: f32,
    ) -> bool {
        let native_size = (self.snap.video_w, self.snap.video_h);
        self.surface
            .as_mut()
            .is_some_and(|s| s.paint_video(ui, frame, rect, corner_radius, native_size))
    }

    pub fn current_time(&self) -> f64 {
        if self.snap.time_pos.is_finite() {
            self.snap.time_pos.max(0.0)
        } else {
            0.0
        }
    }

    pub fn duration(&self, queue: &QueueState) -> f64 {
        if self.snap.duration.is_finite() && self.snap.duration > 0.0 {
            return self.snap.duration;
        }
        queue
            .active
            .as_ref()
            .and_then(|a| {
                a.stream
                    .as_ref()
                    .map(|s| s.length_secs as f64)
                    .filter(|&d| d > 0.0)
                    .or_else(|| {
                        a.video
                            .duration_secs
                            .map(|d| d as f64)
                            .filter(|&d| d > 0.0)
                    })
            })
            .unwrap_or(0.0)
    }

    pub fn is_live(&self, queue: &QueueState) -> bool {
        queue.active.as_ref().is_some_and(active_is_live)
    }

    pub fn is_paused(&self) -> bool {
        self.snap.paused
    }

    pub fn is_buffering(&self) -> bool {
        self.snap.buffering || self.fallback_in_flight
    }

    pub fn quality_options(&self) -> &[u32] {
        &self.quality_options
    }

    pub fn selected_quality(&self) -> u32 {
        self.selected_quality
    }

    pub fn audio_options(&self) -> &[String] {
        &self.audio_options
    }

    pub fn selected_audio(&self) -> Option<&str> {
        self.selected_audio.as_deref()
    }

    pub fn selected_caption(&self) -> Option<usize> {
        self.selected_caption
    }

    pub fn translate_lang(&self) -> Option<&str> {
        self.translate_lang.as_deref()
    }

    pub fn selected_speed(&self) -> f64 {
        self.selected_speed
    }

    pub fn volume(&self) -> f64 {
        self.volume
    }

    pub fn muted(&self) -> bool {
        self.muted || self.sb_muted_active || self.volume <= 0.5
    }

    pub fn toggle_pause(&mut self) {
        self.cancel_upnext();
        if self.snap.eof_reached {
            if self.replay_last_media(None, false) {
                let snap = Arc::make_mut(&mut self.snap);
                snap.time_pos = 0.0;
                snap.paused = false;
                snap.eof_reached = false;
                return;
            }
            if let Some(eng) = &self.engine {
                eng.seek_absolute(0.0);
                eng.set_paused(false);
            }
            let snap = Arc::make_mut(&mut self.snap);
            snap.time_pos = 0.0;
            snap.paused = false;
            snap.eof_reached = false;
            return;
        }
        let next = !self.snap.paused;
        Arc::make_mut(&mut self.snap).paused = next;
        if let Some(eng) = &self.engine {
            eng.set_paused(next);
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        if !paused {
            self.cancel_upnext();
        }
        Arc::make_mut(&mut self.snap).paused = paused;
        if let Some(eng) = &self.engine {
            eng.set_paused(paused);
        }
    }

    pub fn seek_to(&mut self, secs: f64, queue: &QueueState) {
        if !secs.is_finite() {
            return;
        }
        self.cancel_upnext();
        let dur = self.duration(queue);
        let target = if dur > 0.0 {
            secs.clamp(0.0, dur)
        } else {
            secs.max(0.0)
        };
        if self.snap.eof_reached && self.replay_last_media((target > 0.5).then_some(target), self.snap.paused) {
            let snap = Arc::make_mut(&mut self.snap);
            snap.time_pos = target;
            snap.eof_reached = false;
            return;
        }
        Arc::make_mut(&mut self.snap).time_pos = target;
        if let Some(eng) = &self.engine {
            eng.seek_absolute(target);
        }
    }

    pub fn seek_relative(&mut self, delta: f64, queue: &QueueState) {
        if !delta.is_finite() {
            return;
        }
        let target = self.current_time() + delta;
        self.seek_to(target, queue);
    }

    pub fn jump_to_live(&mut self, queue: &QueueState) {
        self.cancel_upnext();
        let dur = self.duration(queue);
        let target = if dur > 0.0 {
            (dur - 1.5).max(0.0)
        } else {
            (self.current_time() + self.snap.cache_duration).max(0.0)
        };
        let snap = Arc::make_mut(&mut self.snap);
        snap.time_pos = target;
        snap.paused = false;
        if let Some(eng) = &self.engine {
            eng.seek_absolute(target);
            eng.set_paused(false);
        }
    }

    pub fn set_volume(
        &mut self,
        vol: f64,
        svc: &AppServices,
        settings: &mut Settings,
        persist: bool,
    ) {
        if !vol.is_finite() {
            return;
        }
        let clamped = vol.clamp(0.0, 100.0);
        self.volume = clamped;
        if clamped > 0.0 {
            self.muted = false;
            if self.sb_muted_active {
                if let Some(u) = self.sb_active_mute_uuid.take() {
                    self.sb_unmuted_uuids.insert(u);
                }
                self.sb_muted_active = false;
            }
            if let Some(eng) = &self.engine {
                eng.set_mute(false);
            }
        }
        if let Some(eng) = &self.engine {
            eng.set_volume(clamped);
        }
        settings.volume = clamped;
        if persist {
            let updated = svc.apply_settings(|s| s.volume = clamped);
            *settings = updated;
        }
    }

    pub fn toggle_mute(&mut self) {
        if self.sb_muted_active {
            if let Some(u) = self.sb_active_mute_uuid.take() {
                self.sb_unmuted_uuids.insert(u);
            }
            self.sb_muted_active = false;
            self.muted = false;
            if self.volume <= 1.0 {
                self.volume = 50.0;
                if let Some(eng) = &self.engine {
                    eng.set_volume(50.0);
                }
            }
            if let Some(eng) = &self.engine {
                eng.set_mute(false);
            }
            return;
        }

        let currently_muted = self.muted || self.volume <= 1.0;
        let next_m = !currently_muted;
        if !next_m && self.volume <= 1.0 {
            self.volume = 50.0;
            if let Some(eng) = &self.engine {
                eng.set_volume(50.0);
            }
        }
        self.muted = next_m;
        if let Some(eng) = &self.engine {
            eng.set_mute(next_m);
        }
    }

    pub fn set_speed(
        &mut self,
        speed: f64,
        svc: &AppServices,
        settings: &mut Settings,
        is_live: bool,
    ) {
        if is_live {
            self.selected_speed = 1.0;
            if let Some(eng) = &self.engine {
                eng.set_speed(1.0);
            }
            return;
        }
        if !speed.is_finite() {
            return;
        }
        let clamped = speed.clamp(0.25, 3.0);
        self.selected_speed = clamped;
        if let Some(eng) = &self.engine {
            eng.set_speed(clamped);
        }
        let updated = svc.apply_settings(|s| s.default_speed = clamped);
        *settings = updated;
    }

    pub fn set_quality(
        &mut self,
        q: u32,
        svc: &AppServices,
        queue: &QueueState,
        settings: &Settings,
    ) {
        self.selected_quality = q;
        self.fallback_codec_override = None;
        self.track_switch_gen = self.track_switch_gen.wrapping_add(1);
        self.fallback_in_flight = false;
        self.playback_error = None;
        if !self.offline_mode {
            let pos = if self.is_live(queue) {
                None
            } else {
                Some(self.current_time())
            };
            let paused = self.snap.paused;
            self.load_online_media_with_pos(svc, queue, settings, pos, paused);
        }
    }

    pub fn set_audio_lang(
        &mut self,
        lang: Option<String>,
        svc: &AppServices,
        queue: &QueueState,
        settings: &Settings,
    ) {
        self.selected_audio = lang.filter(|s| !s.trim().is_empty());
        self.track_switch_gen = self.track_switch_gen.wrapping_add(1);
        self.fallback_in_flight = false;
        self.playback_error = None;
        if !self.offline_mode {
            let pos = if self.is_live(queue) {
                None
            } else {
                Some(self.current_time())
            };
            let paused = self.snap.paused;
            self.load_online_media_with_pos(svc, queue, settings, pos, paused);
        }
    }

    pub fn set_caption(
        &mut self,
        idx: Option<usize>,
        svc: &AppServices,
        _queue: &QueueState,
        settings: &Settings,
    ) {
        let valid = idx.filter(|&i| i < self.captions.len());
        self.selected_caption = valid;
        if let Some(i) = valid {
            self.last_caption = Some(i);
            svc.sync_caption_cookie();
        }
        let sub_url = valid
            .and_then(|i| self.captions.get(i))
            .map(|c| c.proxy_url.clone());
        if let Some(req) = self.last_load_req.as_mut() {
            req.subtitle_url = sub_url.clone();
        }
        if let Some(eng) = &self.engine {
            eng.set_subtitle(sub_url, settings.caption_font_size, settings.caption_bg_opacity);
        }
    }

    pub fn toggle_captions(&mut self, svc: &AppServices, queue: &QueueState, settings: &Settings) {
        if let Some(cur) = self.selected_caption {
            self.last_caption = Some(cur);
            self.set_caption(None, svc, queue, settings);
        } else if !self.captions.is_empty() {
            let target = self
                .last_caption
                .filter(|&i| i < self.captions.len())
                .or_else(|| {
                    pick_preferred_caption(
                        &self.captions,
                        &settings.captions_lang,
                        &settings.ui_language,
                        &settings.language,
                    )
                });
            self.set_caption(target, svc, queue, settings);
        }
    }

    pub fn set_translate_lang(
        &mut self,
        tlang: Option<String>,
        svc: &AppServices,
        queue: &QueueState,
        settings: &Settings,
    ) {
        let normalized = tlang
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.translate_lang = normalized.clone();
        self.captions =
            rebuild_caption_urls(&svc.proxy, &self.captions, normalized.as_deref().unwrap_or(""));
        if self.selected_caption.is_some() {
            let cur = self.selected_caption;
            self.set_caption(cur, svc, queue, settings);
        }
    }

    pub fn set_audio_only(
        &mut self,
        audio_only: bool,
        svc: &AppServices,
        queue: &mut QueueState,
        settings: &Settings,
    ) {
        queue.audio_only = audio_only;
        self.track_switch_gen = self.track_switch_gen.wrapping_add(1);
        self.fallback_in_flight = false;
        self.playback_error = None;
        if let Some(eng) = &self.engine {
            eng.set_audio_only(audio_only);
        }
        if !self.offline_mode && queue.active.as_ref().and_then(|a| a.stream.as_ref()).is_some() {
            let pos = if self.is_live(queue) {
                None
            } else {
                Some(self.current_time())
            };
            let paused = self.snap.paused;
            self.load_online_media_with_pos(svc, queue, settings, pos, paused);
        }
    }

    pub fn set_hwdec(&mut self, enabled: bool) {
        self.last_hwdec = enabled;
        if let Some(eng) = &self.engine {
            eng.set_hwdec(enabled);
        }
    }

    pub fn apply_caption_style(&mut self, font_size: u32, bg_opacity: u32) {
        self.last_caption_style = (font_size, bg_opacity);
        if let Some(eng) = &self.engine {
            eng.set_caption_style(font_size, bg_opacity);
        }
    }

    pub fn set_osd(&mut self, text: impl Into<String>) {
        self.osd = Some((text.into(), Instant::now()));
    }

    pub fn take_shorts_nav_delta(&mut self) -> i32 {
        std::mem::replace(&mut self.shorts_nav_delta, 0)
    }

    pub fn take_shorts_double_clicked(&mut self) -> bool {
        std::mem::replace(&mut self.shorts_double_clicked, false)
    }

    pub fn tick(
        &mut self,
        ctx: &egui::Context,
        svc: &AppServices,
        settings: &mut Settings,
        nav: &mut NavState,
        auth: &AuthState,
        queue: &mut QueueState,
    ) {
        if let Some(eng) = &self.engine {
            let cur_gen = eng.snapshot_gen();
            if cur_gen != self.snap_gen {
                self.snap = eng.snapshot_arc();
                self.snap_gen = cur_gen;
            }
        }

        // Complete deferred single-click play/pause if no double-click arrived.
        if let Some(clicked_at) = self.pending_single_click {
            if clicked_at.elapsed() >= SINGLE_CLICK_DELAY {
                self.pending_single_click = None;
                if queue.active.is_some() {
                    self.toggle_pause();
                    self.controls_last_active = Instant::now();
                    self.controls_visible = true;
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(30));
            }
        }

        // Expire transient overlays & schedule repaints while active.
        if let Some((_, at)) = &self.osd {
            if at.elapsed() >= OSD_DURATION {
                self.osd = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }
        if let Some(toast) = &self.sb_toast {
            if toast.created_at.elapsed() >= SB_TOAST_DURATION {
                self.sb_toast = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
        if let Some((_, _, at)) = &self.sb_manual_vote_status {
            if at.elapsed() >= SB_VOTE_STATUS_DURATION {
                self.sb_manual_vote_status = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }

        // Controls auto-hide logic.
        let keep_controls = queue.active.is_none()
            || self.snap.paused
            || self.show_settings
            || self.scrub_frac.is_some()
            || self.stage_swipe.as_ref().is_some_and(|s| s.active)
            || self.loading
            || self.is_buffering()
            || self.playback_error.is_some()
            || self.upnext_countdown.is_some();
        if keep_controls {
            self.controls_visible = true;
            self.controls_last_active = Instant::now();
        } else if self.controls_visible {
            if self.controls_last_active.elapsed() >= CONTROLS_HIDE_DELAY {
                self.controls_visible = false;
            } else {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }

        // Tear down libmpv after a brief grace period once playback is fully closed.
        if queue.active.is_none() && self.engine.is_some() && !self.pending_mpv_teardown {
            let since = *self.mpv_idle_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= MPV_IDLE_TEARDOWN_DELAY {
                self.pending_mpv_teardown = true;
                self.mpv_idle_since = None;
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        } else if queue.active.is_some() {
            self.mpv_idle_since = None;
            self.pending_mpv_teardown = false;
        }

        // Detect load epoch or reload tick changes.
        let key = (queue.load_epoch, queue.reload_tick);
        if key != self.last_loaded_key {
            let is_new_epoch = key.0 != self.last_loaded_key.0;
            let is_reload = key.1 != self.last_loaded_key.1 && key.1 > 0;
            self.last_loaded_key = key;
            self.handle_media_transition(ctx, svc, settings, queue, is_new_epoch, is_reload);
        }

        // Apply deferred initial_seek if media is already loaded.
        if !self.loading
            && self.snap.file_loaded
            && let Some(target_secs) = queue.initial_seek.take()
        {
            self.seek_to(target_secs, queue);
        }

        // Sleep timer wall-clock check.
        if let Some(end_ts) = self.sleep_timer_end {
            if now_unix() >= end_ts {
                self.sleep_timer_end = None;
                self.sleep_preset = SleepTimerPreset::Off;
                self.cancel_upnext();
                self.set_paused(true);
                self.set_osd(tr(&settings.ui_language, "Sleep timer paused playback"));
            } else {
                ctx.request_repaint_after(Duration::from_secs(1));
            }
        }

        // Up Next 5s countdown tick.
        if let Some(cd) = &self.upnext_countdown {
            if cd.started_at.elapsed() >= Duration::from_secs(u64::from(cd.total_secs)) {
                self.advance_upnext(settings, nav, queue);
            } else {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }

        // Active playback telemetry: progress persistence, watchtime pings, SponsorBlock, 30s fallback reset.
        if let Some(active) = queue.active.as_ref() {
            let vid = active.video.id.clone();
            let is_live = active_is_live(active);
            let is_short = active.video.is_short || matches!(nav.current(), Route::Shorts { .. });
            let dur = self.duration(queue);
            let cur = self.current_time();
            let playing = self.snap.file_loaded
                && !self.snap.paused
                && !self.snap.buffering
                && !self.snap.eof_reached;

            if self.snap.file_loaded {
                self.ever_loaded_current = true;
            }

            if playing {
                let since = *self.playing_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= STABLE_PLAYBACK_RESET {
                    self.failed_sources.clear();
                    self.same_source_refreshed = false;
                    self.tried_full_refresh_reset = false;
                    self.playing_since = Some(Instant::now());
                }
            } else if !self.snap.buffering {
                self.playing_since = None;
            }

            if !is_live && !is_short && self.snap.file_loaded && cur > 0.0 {
                if dur >= 15.0 && cur >= dur * 0.95 {
                    if self.last_saved_pos > 0.0 {
                        svc.store.clear_playback_progress(&vid);
                        self.last_saved_pos = 0.0;
                        self.last_progress_save = Some(Instant::now());
                    }
                } else if cur > 5.0
                    && self
                        .last_progress_save
                        .is_none_or(|t| t.elapsed() >= PROGRESS_SAVE_INTERVAL)
                    && (cur - self.last_saved_pos).abs() >= 1.0
                {
                    svc.store.save_playback_progress(&vid, cur, dur);
                    self.last_saved_pos = cur;
                    self.last_progress_save = Some(Instant::now());
                }
            }

            if !self.offline_mode
                && auth.has_web
                && svc.yt.has_web_auth()
                && settings.history_enabled
                && is_valid_video_id(&vid)
                && self.snap.file_loaded
            {
                self.send_watchtime_progress(svc, &vid, cur, dur, playing);
            } else if self.wt_tx.is_some() && (!auth.has_web || !settings.history_enabled) {
                self.finish_watchtime();
            }

            if settings.sponsorblock
                && !self.offline_mode
                && self.snap.file_loaded
                && !active.segments.is_empty()
            {
                let segs = Arc::clone(&active.segments);
                self.tick_sponsorblock(svc, settings, &segs, cur);
            }
        }

        // Handle EOF events for the active load generation.
        if self.snap.eof_seq != self.last_eof_seq {
            self.last_eof_seq = self.snap.eof_seq;
            if self.snap.load_gen == self.load_gen && queue.active.is_some() {
                self.handle_eof(svc, settings, nav, queue);
            }
        }

        // Handle playback errors for the active load generation.
        if self.snap.error_seq != self.last_error_seq {
            self.last_error_seq = self.snap.error_seq;
            if self.snap.load_gen == self.load_gen
                && !self.fallback_in_flight
                && queue.active.is_some()
            {
                let err_msg = self
                    .snap
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "Unable to load video stream".to_string());
                let is_decode = self.snap.last_error_is_decode || is_media_decode_error(&err_msg);
                self.handle_playback_error(svc, settings, queue, err_msg, is_decode);
            }
        }

        if let Some(eng) = &self.engine {
            let mode = if self.controls_visible || self.show_stats || self.scrub_frac.is_some() {
                TIME_REPAINT_4HZ
            } else if queue.audio_only
                || !self.video_visible
                || queue.active.as_ref().is_some_and(|a| !a.segments.is_empty())
            {
                TIME_REPAINT_1HZ
            } else {
                TIME_REPAINT_NONE
            };
            eng.set_time_repaint_mode(mode);
        }
    }

    pub fn handle_event(
        &mut self,
        ev: &mut Option<AppEvent>,
        svc: &AppServices,
        settings: &mut Settings,
        _nav: &mut NavState,
        _auth: &AuthState,
        queue: &mut QueueState,
    ) {
        match ev.as_ref() {
            Some(AppEvent::StreamsLoaded { .. }) => {
                if let Some(AppEvent::StreamsLoaded { epoch, tick, res }) = ev.take() {
                    if epoch != queue.load_epoch || tick != queue.reload_tick {
                        return;
                    }
                    self.on_streams_loaded(svc, settings, queue, tick, res.map(|s| *s));
                }
            }
            Some(AppEvent::FallbackStreamsLoaded { .. }) => {
                if let Some(AppEvent::FallbackStreamsLoaded {
                    epoch,
                    source_excluded,
                    res,
                }) = ev.take()
                {
                    if epoch != queue.load_epoch
                        || epoch != self.fallback_epoch
                        || self.track_switch_gen != self.fallback_track_gen
                    {
                        return;
                    }
                    self.on_fallback_streams_loaded(
                        svc,
                        settings,
                        queue,
                        source_excluded,
                        res.map(|s| *s),
                    );
                }
            }
            Some(AppEvent::WatchLoaded { .. }) => {
                if let Some(AppEvent::WatchLoaded {
                    epoch,
                    video_id,
                    res,
                }) = ev.take()
                    && epoch == queue.load_epoch
                    && let Ok(watch) = res
                {
                    self.on_watch_loaded(queue, &video_id, *watch);
                }
            }
            Some(AppEvent::SponsorSegmentsLoaded { .. }) => {
                if let Some(AppEvent::SponsorSegmentsLoaded { epoch, segments }) = ev.take()
                    && epoch == queue.load_epoch
                    && let Some(a) = queue.active.as_mut()
                {
                    a.segments = Arc::from(segments);
                }
            }
            Some(AppEvent::RydLoaded { .. }) => {
                if let Some(AppEvent::RydLoaded { epoch, ryd }) = ev.take()
                    && epoch == queue.load_epoch
                    && let Some(a) = queue.active.as_mut()
                {
                    a.ryd = Some(ryd);
                }
            }
            Some(AppEvent::SettingsChanged(new_st)) => {
                let cap_style = (new_st.caption_font_size, new_st.caption_bg_opacity);
                if cap_style != self.last_caption_style {
                    self.apply_caption_style(new_st.caption_font_size, new_st.caption_bg_opacity);
                }
                if new_st.hardware_acceleration != self.last_hwdec {
                    self.set_hwdec(new_st.hardware_acceleration);
                }
                if new_st.codec_pref != self.last_codec_pref {
                    self.last_codec_pref = new_st.codec_pref.clone();
                    self.fallback_codec_override = None;
                    if !self.offline_mode
                        && queue.active.as_ref().and_then(|a| a.stream.as_ref()).is_some()
                    {
                        self.track_switch_gen = self.track_switch_gen.wrapping_add(1);
                        self.fallback_in_flight = false;
                        self.playback_error = None;
                        let pos = if self.is_live(queue) {
                            None
                        } else {
                            Some(self.current_time())
                        };
                        let paused = self.snap.paused;
                        let next_settings = new_st.clone();
                        self.load_online_media_with_pos(svc, queue, &next_settings, pos, paused);
                    }
                }
            }
            Some(AppEvent::Custom(any)) if any.is::<PlayerInternalEvent>() => {
                if let Some(AppEvent::Custom(boxed)) = ev.take()
                    && let Ok(internal) = boxed.downcast::<PlayerInternalEvent>()
                {
                    match *internal {
                        PlayerInternalEvent::SbVoteResult { uuid, msg } => {
                            if let Some(toast) = self.sb_toast.as_mut()
                                && toast.uuid == uuid
                            {
                                toast.vote_status = Some(msg.clone());
                            }
                            self.sb_manual_vote_status = Some((uuid, msg, Instant::now()));
                        }
                        PlayerInternalEvent::SbSubmitResult { epoch, ok, msg } => {
                            self.sb_submitting = false;
                            if epoch == queue.load_epoch {
                                if ok {
                                    self.sb_mark_start = None;
                                    self.sb_mark_end = None;
                                }
                                self.sb_submit_msg = Some((!ok, msg));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub fn handle_shortcuts(
        &mut self,
        ctx: &egui::Context,
        svc: &AppServices,
        settings: &mut Settings,
        nav: &mut NavState,
        auth: &AuthState,
        queue: &mut QueueState,
    ) {
        let events = ctx.input(|i| {
            if i.events
                .iter()
                .any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))
            {
                i.events.clone()
            } else {
                Vec::new()
            }
        });
        if events.is_empty() {
            return;
        }
        let text_focused = ctx.text_edit_focused();

        for event in events {
            let egui::Event::Key {
                key,
                pressed: true,
                repeat,
                modifiers,
                ..
            } = event
            else {
                continue;
            };

            if key == egui::Key::Escape
                && !modifiers.any()
                && !repeat
                && !egui::Popup::is_any_open(ctx)
            {
                if self.show_shortcuts {
                    self.show_shortcuts = false;
                } else if self.show_stats {
                    self.show_stats = false;
                } else if self.show_settings {
                    self.show_settings = false;
                } else if queue.show_queue {
                    queue.show_queue = false;
                } else if queue.is_fullscreen {
                    queue.is_fullscreen = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                } else if queue.pip_window {
                    self.exit_pip_window(ctx, settings, queue);
                }
                continue;
            }

            if text_focused || auth.show_modal {
                continue;
            }

            // UI scale zoom: Ctrl/Cmd + Plus/Equals/Minus/0
            if modifiers.command && !modifiers.alt {
                let zoom_cmd = match key {
                    egui::Key::Plus | egui::Key::Equals => Some(1),
                    egui::Key::Minus => Some(-1),
                    egui::Key::Num0 => Some(0),
                    _ => None,
                };
                if let Some(cmd) = zoom_cmd {
                    let cur = settings.ui_scale;
                    let next_val = if cmd == 0 {
                        0
                    } else {
                        let base = if cur == 0 { 100 } else { cur };
                        if cmd > 0 {
                            UI_SCALE_STEPS
                                .iter()
                                .copied()
                                .find(|&v| v > base)
                                .unwrap_or(150)
                        } else {
                            UI_SCALE_STEPS
                                .iter()
                                .copied()
                                .rev()
                                .find(|&v| v < base)
                                .unwrap_or(75)
                        }
                    };
                    let updated = svc.apply_settings(|st| st.ui_scale = next_val);
                    *settings = updated;
                    apply_theme(ctx, settings.theme == "light", settings.ui_scale);
                    let label = if settings.ui_scale == 0 {
                        tr(&settings.ui_language, "Auto").to_string()
                    } else {
                        format!("{}%", settings.ui_scale)
                    };
                    self.set_osd(label);
                    continue;
                }
            }

            // Alt+Left / Alt+Right browser navigation.
            if modifiers.alt && !modifiers.command && !modifiers.shift {
                match key {
                    egui::Key::ArrowLeft => {
                        nav.back();
                        continue;
                    }
                    egui::Key::ArrowRight => {
                        nav.forward();
                        continue;
                    }
                    _ => {}
                }
            }

            // `/` focuses search bar.
            if key == egui::Key::Slash && !modifiers.any() && !repeat {
                nav.search_focused = true;
                continue;
            }

            // `?` toggles keyboard shortcuts modal.
            if (key == egui::Key::Questionmark
                || (key == egui::Key::Slash && modifiers.shift && !modifiers.command && !modifiers.alt))
                && !repeat
            {
                self.show_shortcuts = !self.show_shortcuts;
                continue;
            }

            if self.show_shortcuts || queue.active.is_none() {
                continue;
            }

            let lang = settings.ui_language.clone();
            let is_live = self.is_live(queue);
            let on_shorts = matches!(nav.current(), Route::Shorts { .. });

            match key {
                egui::Key::Space | egui::Key::K if !modifiers.any() && !repeat => {
                    self.toggle_pause();
                    let lbl = if self.snap.paused {
                        tr(&lang, "Paused")
                    } else {
                        tr(&lang, "Play")
                    };
                    self.set_osd(lbl);
                }
                egui::Key::J if !modifiers.any() => {
                    self.seek_relative(-10.0, queue);
                    self.set_osd("-10s");
                }
                egui::Key::L if !modifiers.any() => {
                    self.seek_relative(10.0, queue);
                    self.set_osd("+10s");
                }
                egui::Key::ArrowLeft if modifiers.command && !modifiers.alt => {
                    self.seek_chapter(false, queue);
                }
                egui::Key::ArrowRight if modifiers.command && !modifiers.alt => {
                    self.seek_chapter(true, queue);
                }
                egui::Key::ArrowLeft if !modifiers.any() => {
                    self.seek_relative(-5.0, queue);
                    self.set_osd("-5s");
                }
                egui::Key::ArrowRight if !modifiers.any() => {
                    self.seek_relative(5.0, queue);
                    self.set_osd("+5s");
                }
                egui::Key::ArrowUp if !modifiers.any() => {
                    if on_shorts {
                        if !repeat {
                            self.shorts_nav_delta -= 1;
                        }
                    } else {
                        let next_v = (self.volume + 5.0).clamp(0.0, 100.0);
                        self.set_volume(next_v, svc, settings, true);
                        self.set_osd(format!("{} {}%", tr(&lang, "Volume"), next_v.round() as i64));
                    }
                }
                egui::Key::ArrowDown if !modifiers.any() => {
                    if on_shorts {
                        if !repeat {
                            self.shorts_nav_delta += 1;
                        }
                    } else {
                        let next_v = (self.volume - 5.0).clamp(0.0, 100.0);
                        self.set_volume(next_v, svc, settings, true);
                        self.set_osd(format!("{} {}%", tr(&lang, "Volume"), next_v.round() as i64));
                    }
                }
                egui::Key::M if !modifiers.any() && !repeat => {
                    self.toggle_mute();
                    let lbl = if self.muted() {
                        tr(&lang, "Mute")
                    } else {
                        tr(&lang, "Unmute")
                    };
                    self.set_osd(lbl);
                }
                egui::Key::F | egui::Key::F11 if !modifiers.any() && !repeat => {
                    self.toggle_fullscreen(ctx, settings, queue);
                }
                egui::Key::T if !modifiers.any() && !repeat => {
                    if matches!(nav.current(), Route::Watch { .. }) {
                        queue.theater = !queue.theater;
                        let theater = queue.theater;
                        let updated = svc.apply_settings(|s| s.theater_mode = theater);
                        *settings = updated;
                    }
                }
                egui::Key::I if !modifiers.any() && !repeat => {
                    self.toggle_miniplayer(ctx, nav, queue);
                }
                egui::Key::C if !modifiers.any() && !repeat => {
                    self.toggle_captions(svc, queue, settings);
                    let lbl = match self.selected_caption.and_then(|i| self.captions.get(i)) {
                        Some(c) => format!("{}: {}", tr(&lang, "Captions"), c.name),
                        None => format!("{}: {}", tr(&lang, "Captions"), tr(&lang, "Off")),
                    };
                    self.set_osd(lbl);
                }
                egui::Key::Num0
                | egui::Key::Num1
                | egui::Key::Num2
                | egui::Key::Num3
                | egui::Key::Num4
                | egui::Key::Num5
                | egui::Key::Num6
                | egui::Key::Num7
                | egui::Key::Num8
                | egui::Key::Num9
                    if !modifiers.any() && !repeat =>
                {
                    let digit = match key {
                        egui::Key::Num0 => 0u64,
                        egui::Key::Num1 => 1,
                        egui::Key::Num2 => 2,
                        egui::Key::Num3 => 3,
                        egui::Key::Num4 => 4,
                        egui::Key::Num5 => 5,
                        egui::Key::Num6 => 6,
                        egui::Key::Num7 => 7,
                        egui::Key::Num8 => 8,
                        _ => 9,
                    };
                    let dur = self.duration(queue);
                    if dur > 0.0 {
                        self.seek_to(dur * (digit as f64 / 10.0), queue);
                        self.set_osd(format!("{}%", digit * 10));
                    }
                }
                egui::Key::Comma | egui::Key::Period
                    if modifiers.shift && !modifiers.command && !modifiers.alt && !repeat =>
                {
                    if is_live {
                        self.set_speed(1.0, svc, settings, true);
                        self.set_osd("1x");
                    } else {
                        let cur = self.selected_speed;
                        let cur_idx = SPEED_OPTIONS
                            .iter()
                            .enumerate()
                            .min_by(|(_, a), (_, b)| (*a - cur).abs().total_cmp(&(*b - cur).abs()))
                            .map(|(i, _)| i)
                            .unwrap_or(3);
                        let next_idx = if key == egui::Key::Comma {
                            cur_idx.saturating_sub(1)
                        } else {
                            (cur_idx + 1).min(SPEED_OPTIONS.len() - 1)
                        };
                        let next_spd = SPEED_OPTIONS[next_idx];
                        self.set_speed(next_spd, svc, settings, false);
                        self.set_osd(format!("{next_spd}x"));
                    }
                }
                egui::Key::Comma | egui::Key::Period if !modifiers.any() => {
                    if self.snap.paused {
                        self.cancel_upnext();
                        let forward = key == egui::Key::Period;
                        if let Some(eng) = &self.engine {
                            eng.frame_step(forward);
                        }
                        self.set_osd(if forward { "+1 frame" } else { "-1 frame" });
                    }
                }
                egui::Key::Home if !modifiers.any() => {
                    self.seek_to(0.0, queue);
                    self.set_osd("0:00");
                }
                egui::Key::End if !modifiers.any() => {
                    if is_live {
                        self.jump_to_live(queue);
                        self.set_osd(tr(&lang, "Live"));
                    } else {
                        let dur = self.duration(queue);
                        if dur > 0.0 {
                            self.seek_to((dur - 0.1).max(0.0), queue);
                            self.set_osd("End");
                        }
                    }
                }
                egui::Key::N if modifiers.shift && !modifiers.command && !modifiers.alt && !repeat => {
                    if on_shorts {
                        self.shorts_nav_delta += 1;
                    } else {
                        self.play_next_track(settings, nav, queue);
                    }
                }
                egui::Key::P if modifiers.shift && !modifiers.command && !modifiers.alt && !repeat => {
                    if on_shorts {
                        self.shorts_nav_delta -= 1;
                    } else {
                        self.play_prev_track(nav, queue);
                    }
                }
                _ => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint_stage(
        &mut self,
        ui: &mut egui::Ui,
        frame: &mut eframe::Frame,
        rect: egui::Rect,
        corner_radius: f32,
        is_shorts: bool,
        svc: &AppServices,
        settings: &mut Settings,
        nav: &mut NavState,
        auth: &mut AuthState,
        queue: &mut QueueState,
        images: &ImageCache,
        palette: Palette,
    ) {
        widget::paint_stage(
            self,
            ui,
            frame,
            rect,
            corner_radius,
            is_shorts,
            svc,
            settings,
            nav,
            auth,
            queue,
            images,
            palette,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint_mini_player(
        &mut self,
        ctx: &egui::Context,
        frame: &mut eframe::Frame,
        svc: &AppServices,
        settings: &mut Settings,
        nav: &mut NavState,
        auth: &mut AuthState,
        queue: &mut QueueState,
        images: &ImageCache,
        palette: Palette,
    ) {
        widget::paint_mini_player(
            self,
            ctx,
            frame,
            svc,
            settings,
            nav,
            auth,
            queue,
            images,
            palette,
        );
    }

    pub fn paint_shortcuts_modal(&mut self, ctx: &egui::Context, lang: &str, palette: Palette) {
        widget::paint_shortcuts_modal(self, ctx, lang, palette);
    }

    pub fn shutdown(&mut self, gl: Option<&eframe::glow::Context>) {
        self.finish_watchtime();
        self.pending_mpv_teardown = false;
        self.mpv_idle_since = None;
        if let Some(mut surface) = self.surface.take() {
            surface.shutdown(gl);
        }
        if let Some(mut engine) = self.engine.take() {
            engine.shutdown();
        }
    }

    pub fn flush_deferred_memory_tasks(
        &mut self,
        ui: &mut egui::Ui,
        video_hidden: bool,
        on_teardown_done: impl FnOnce() + Send + 'static,
    ) {
        if self.pending_mpv_teardown {
            self.pending_mpv_teardown = false;
            self.mpv_idle_since = None;
            self.finish_watchtime();
            if let (Some(surface), Some(engine)) = (self.surface.take(), self.engine.take()) {
                surface.schedule_shutdown_with_engine(engine, ui, on_teardown_done);
            } else if let Some(mut engine) = self.engine.take() {
                engine.shutdown();
                on_teardown_done();
            }
            return;
        }

        if video_hidden && let Some(surface) = self.surface.as_mut() {
            surface.shrink_if_hidden(ui);
        }
    }

    // -----------------------------------------------------------------------
    // Internal playback lifecycle helpers
    // -----------------------------------------------------------------------

    fn ensure_mpv_ready(&mut self, ctx: &egui::Context, settings: &Settings) {
        if self.engine.is_some() || self.mpv_init_error.is_some() {
            return;
        }
        match MpvEngine::new(settings.hardware_acceleration, ctx.clone()) {
            Ok(mut eng) => {
                eng.set_volume(self.volume);
                eng.set_mute(self.muted);
                eng.set_speed(self.selected_speed);
                eng.set_caption_style(settings.caption_font_size, settings.caption_bg_opacity);
                match MpvSurface::new_from_parts(
                    self.lazy_gl.as_ref(),
                    self.lazy_get_proc_address.as_ref(),
                    ctx.clone(),
                    &eng,
                ) {
                    Ok(surf) => {
                        surf.set_video_visible(self.video_visible);
                        let cur_gen = eng.snapshot_gen();
                        self.snap = eng.snapshot_arc();
                        self.snap_gen = cur_gen;
                        self.engine = Some(eng);
                        self.surface = Some(surf);
                        self.mpv_init_error = None;
                    }
                    Err(err) => {
                        eng.shutdown();
                        self.mpv_init_error = Some(err);
                    }
                }
            }
            Err(err) => {
                self.mpv_init_error = Some(err);
            }
        }
    }

    fn handle_media_transition(
        &mut self,
        ctx: &egui::Context,
        svc: &AppServices,
        settings: &Settings,
        queue: &mut QueueState,
        is_new_epoch: bool,
        is_reload: bool,
    ) {
        let Some(media) = queue.active.clone() else {
            self.finish_watchtime();
            if let Some(eng) = &self.engine {
                eng.stop();
            }
            svc.proxy.clear_remote_entries();
            if queue.is_fullscreen {
                queue.is_fullscreen = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }
            if queue.pip_window {
                self.exit_pip_window(ctx, settings, queue);
            }
            self.reset_all_session_state();
            return;
        };

        self.ensure_mpv_ready(ctx, settings);

        if is_new_epoch {
            self.finish_watchtime();
            if let Some(eng) = &self.engine {
                eng.stop();
            }
            svc.proxy.clear_remote_entries();
            self.reset_all_session_state();
        } else if is_reload {
            if let Some(eng) = &self.engine {
                eng.stop();
            }
            svc.proxy.clear_remote_entries();
            self.sb_muted_active = false;
            self.sb_active_mute_uuid = None;
            self.failed_sources.clear();
            self.same_source_refreshed = false;
            self.ever_loaded_current = false;
            self.tried_full_refresh_reset = false;
            self.force_skip_hls = false;
            self.fallback_codec_override = None;
            self.fallback_in_flight = false;
            self.pending_net_refresh = false;
            self.playing_since = None;
        }

        self.playback_error = None;
        self.controls_visible = true;
        self.controls_last_active = Instant::now();
        self.current_video_id = media.video.id.clone();

        if let Some((path, is_hls_bundle)) = media.offline_playback.clone() {
            self.load_offline_media(svc, settings, queue, &media, path, is_hls_bundle, is_new_epoch);
            return;
        }

        self.offline_mode = false;
        self.loading = true;

        if is_reload {
            svc.reset_network_state(None);
        }
        svc.sync_caption_cookie();

        let vid = media.video.id.clone();
        let playlist_id = media.playlist_id.clone();
        let epoch = queue.load_epoch;
        let tick = queue.reload_tick;

        // Task A: Resolve playable streams.
        {
            let svc_s = svc.clone();
            let vid_s = vid.clone();
            let start_net_gen = *svc.network_gen.borrow();
            svc.rt.clone().spawn(async move {
                let mut stream_res = svc_s.yt.get_streams(&vid_s).await;
                let net_changed = *svc_s.network_gen.borrow() != start_net_gen;
                if stream_res.is_err() && net_changed {
                    svc_s.yt.invalidate_stream(&vid_s);
                    stream_res = svc_s.yt.get_streams(&vid_s).await;
                }
                if svc_s.yt.take_auth_dirty() {
                    sync_auth_dirty(&svc_s);
                }
                svc_s.emit(AppEvent::StreamsLoaded {
                    epoch,
                    tick,
                    res: stream_res.map(Box::new).map_err(|e| e.to_string()),
                });
            });
        }

        // Task B: Watch metadata, chapters, heatmap, related, playlist.
        if is_valid_video_id(&vid) {
            let svc_w = svc.clone();
            let vid_w = vid.clone();
            let pl_w = playlist_id.clone();
            svc.rt.clone().spawn(async move {
                let res = svc_w.yt.watch_next(&vid_w, pl_w.as_deref()).await;
                if svc_w.yt.take_auth_dirty() {
                    sync_auth_dirty(&svc_w);
                }
                svc_w.emit(AppEvent::WatchLoaded {
                    epoch,
                    video_id: vid_w,
                    res: res.map(Box::new).map_err(|e| e.to_string()),
                });
            });
        }

        // Task C: SponsorBlock segments.
        if settings.sponsorblock && is_valid_video_id(&vid) {
            let cats = active_sb_categories(settings);
            if !cats.is_empty() {
                let svc_sb = svc.clone();
                let vid_sb = vid.clone();
                let server = settings.sponsorblock_server.clone();
                svc.rt.clone().spawn(async move {
                    if let Ok(segments) = svc_sb
                        .services
                        .sponsor_segments(&vid_sb, &server, &cats)
                        .await
                    {
                        svc_sb.emit(AppEvent::SponsorSegmentsLoaded { epoch, segments });
                    }
                });
            }
        }

        // Task D: Return YouTube Dislike votes.
        if settings.ryd && is_valid_video_id(&vid) {
            let svc_ryd = svc.clone();
            let vid_ryd = vid;
            svc.rt.clone().spawn(async move {
                if let Ok(ryd) = svc_ryd.services.ryd_votes(&vid_ryd).await {
                    svc_ryd.emit(AppEvent::RydLoaded { epoch, ryd });
                }
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn load_offline_media(
        &mut self,
        svc: &AppServices,
        settings: &Settings,
        queue: &mut QueueState,
        media: &ActiveMedia,
        path: PathBuf,
        is_hls_bundle: bool,
        is_new_epoch: bool,
    ) {
        self.offline_mode = true;
        self.loading = false;

        if !path.exists() {
            self.playback_error = Some("Downloaded file is missing on disk".to_string());
            return;
        }

        let media_url = if is_hls_bundle {
            svc.proxy.register_offline_hls(path)
        } else {
            let mime = infer_offline_mime(&path.to_string_lossy());
            svc.proxy.register_local_file(path, mime)
        };

        let caps = if let Some((sub_path, sub_lang)) = media.offline_subtitle.clone()
            && sub_path.is_file()
        {
            let sub_url = svc
                .proxy
                .register_local_file(sub_path, "text/vtt; charset=utf-8");
            let label = if sub_lang.is_empty() {
                "Subtitles".to_string()
            } else {
                sub_lang.clone()
            };
            vec![CaptionEntry {
                name: label,
                lang: sub_lang,
                auto: false,
                base_url: String::new(),
                is_translatable: false,
                proxy_url: sub_url,
            }]
        } else {
            Vec::new()
        };
        self.captions = caps;

        if is_new_epoch {
            let init_cap = if settings.captions_enabled && !self.captions.is_empty() {
                Some(0)
            } else {
                None
            };
            self.selected_caption = init_cap;
            self.last_caption = init_cap;
            self.selected_audio = None;
            self.selected_speed = settings.default_speed.clamp(0.25, 3.0);
        }

        let explicit_seek = queue.initial_seek.take();
        let resume = explicit_seek.unwrap_or_else(|| {
            resume_position(
                media.video.is_short,
                media.video.is_live,
                settings.resume_playback,
                svc.store.get_playback_progress(&media.video.id),
                media.video.watched_percent,
                media.video.duration_secs,
            )
        });

        let sub_url = self
            .selected_caption
            .and_then(|i| self.captions.get(i))
            .map(|c| c.proxy_url.clone());

        self.playback_stats = Some(PlaybackStats {
            mode_label: if is_hls_bundle {
                "Offline HLS".to_string()
            } else {
                "Offline".to_string()
            },
            source_label: "Local".to_string(),
            resolution_label: "Local".to_string(),
            codecs_label: "Local".to_string(),
        });

        self.dispatch_load_media(
            media_url,
            None,
            sub_url,
            (resume > 0.5).then_some(resume),
            false,
            false,
            queue.audio_only,
            settings,
        );
    }

    fn on_streams_loaded(
        &mut self,
        svc: &AppServices,
        settings: &Settings,
        queue: &mut QueueState,
        tick: u64,
        res: Result<StreamInfo, String>,
    ) {
        match res {
            Ok(stream) => {
                let mut caps = build_caption_entries(&svc.proxy, &stream);
                if let Some(tlang) = self.translate_lang.as_deref() {
                    caps = rebuild_caption_urls(&svc.proxy, &caps, tlang);
                }
                let q_opts = compute_quality_options(&stream);
                let a_opts = compute_audio_options(&stream);

                self.captions = caps;
                self.storyboard_sheets.clear();
                self.storyboard_registered = false;
                self.quality_options = q_opts.clone();
                self.audio_options = a_opts;

                if tick == 0 {
                    let best_q = if settings.default_quality == 0 {
                        0
                    } else {
                        q_opts
                            .iter()
                            .copied()
                            .find(|&h| h <= settings.default_quality)
                            .or_else(|| q_opts.last().copied())
                            .unwrap_or(settings.default_quality)
                    };
                    let init_audio =
                        hls_audio_choice(&stream, None, settings.original_audio, &settings.language);
                    let init_cap = if settings.captions_enabled {
                        pick_preferred_caption(
                            &self.captions,
                            &settings.captions_lang,
                            &settings.ui_language,
                            &settings.language,
                        )
                    } else {
                        None
                    };
                    self.selected_quality = best_q;
                    self.selected_audio = init_audio;
                    self.selected_caption = init_cap;
                    self.last_caption = init_cap;
                    self.selected_speed = if stream.is_live {
                        1.0
                    } else {
                        settings.default_speed.clamp(0.25, 3.0)
                    };
                } else if self.selected_quality != 0
                    && !q_opts.is_empty()
                    && !q_opts.contains(&self.selected_quality)
                {
                    self.selected_quality = q_opts
                        .iter()
                        .copied()
                        .find(|&h| h <= self.selected_quality)
                        .or_else(|| q_opts.last().copied())
                        .unwrap_or(self.selected_quality);
                }

                let explicit_seek = queue.initial_seek.take();
                let mut resume = explicit_seek;

                if let Some(active) = queue.active.as_mut() {
                    let vid = active.video.id.clone();
                    let enriched = enrich_video_item(
                        &active.video,
                        &vid,
                        active.watch.as_deref(),
                        Some(&stream),
                    );
                    if resume.is_none() {
                        let r = resume_position(
                            enriched.is_short,
                            enriched.is_live || stream.is_live,
                            settings.resume_playback,
                            svc.store.get_playback_progress(&vid),
                            enriched.watched_percent,
                            enriched.duration_secs.or((stream.length_secs > 0).then_some(stream.length_secs)),
                        );
                        if r > 0.5 {
                            resume = Some(r);
                        }
                    }
                    active.video = enriched.clone();
                    active.stream = Some(Arc::new(stream));
                    if let Some(slot) = queue.queue.iter_mut().find(|v| v.id == vid) {
                        *slot = enriched;
                    }
                }

                self.loading = false;
                self.playback_error = None;
                self.load_online_media_with_pos(svc, queue, settings, resume, false);
            }
            Err(err) => {
                self.loading = false;
                self.playback_error = Some(err);
            }
        }
    }

    fn on_fallback_streams_loaded(
        &mut self,
        svc: &AppServices,
        settings: &Settings,
        queue: &mut QueueState,
        source_excluded: StreamSource,
        res: Result<StreamInfo, String>,
    ) {
        self.fallback_in_flight = false;
        match res {
            Ok(stream) => {
                if stream.source != source_excluded {
                    self.same_source_refreshed = false;
                }
                let mut caps = build_caption_entries(&svc.proxy, &stream);
                if let Some(tlang) = self.translate_lang.as_deref() {
                    caps = rebuild_caption_urls(&svc.proxy, &caps, tlang);
                }
                if let Some(cur_cap) = self.selected_caption
                    && cur_cap >= caps.len()
                {
                    let next_cap = pick_preferred_caption(
                        &caps,
                        &settings.captions_lang,
                        &settings.ui_language,
                        &settings.language,
                    );
                    self.selected_caption = next_cap;
                    self.last_caption = next_cap;
                }
                let q_opts = compute_quality_options(&stream);
                let a_opts = compute_audio_options(&stream);

                self.captions = caps;
                self.storyboard_sheets.clear();
                self.storyboard_registered = false;
                self.quality_options = q_opts.clone();
                self.audio_options = a_opts.clone();

                if self.selected_quality != 0
                    && !q_opts.is_empty()
                    && !q_opts.contains(&self.selected_quality)
                {
                    self.selected_quality = q_opts
                        .iter()
                        .copied()
                        .find(|&h| h <= self.selected_quality)
                        .or_else(|| q_opts.last().copied())
                        .unwrap_or(self.selected_quality);
                }
                if let Some(ref lang) = self.selected_audio
                    && !a_opts.is_empty()
                    && !a_opts.contains(lang)
                {
                    self.selected_audio =
                        hls_audio_choice(&stream, None, settings.original_audio, &settings.language);
                }

                if let Some(active) = queue.active.as_mut() {
                    active.stream = Some(Arc::new(stream));
                }

                let resume = queue.initial_seek.take();
                let paused = self.snap.paused;
                self.loading = false;
                self.playback_error = None;
                self.load_online_media_with_pos(svc, queue, settings, resume, paused);
            }
            Err(err) => {
                if self.ever_loaded_current && !self.tried_full_refresh_reset {
                    self.tried_full_refresh_reset = true;
                    self.failed_sources.clear();
                    self.same_source_refreshed = false;
                    self.force_skip_hls = false;
                    if let Some(eng) = &self.engine {
                        eng.stop();
                    }
                    svc.proxy.clear_remote_entries();
                    svc.reset_network_state(None);
                    let Some(vid) = queue.active.as_ref().map(|a| a.video.id.clone()) else {
                        self.loading = false;
                        self.playback_error = Some(err);
                        return;
                    };
                    let epoch = queue.load_epoch;
                    self.fallback_in_flight = true;
                    self.fallback_epoch = epoch;
                    self.fallback_track_gen = self.track_switch_gen;
                    self.playback_error = None;
                    let svc_fb = svc.clone();
                    svc.rt.clone().spawn(async move {
                        svc_fb.yt.invalidate_stream(&vid);
                        let res = svc_fb.yt.get_streams(&vid).await.map_err(|e| e.to_string());
                        if svc_fb.yt.take_auth_dirty() {
                            sync_auth_dirty(&svc_fb);
                        }
                        svc_fb.emit(AppEvent::FallbackStreamsLoaded {
                            epoch,
                            source_excluded,
                            res: res.map(Box::new),
                        });
                    });
                    return;
                }
                self.loading = false;
                self.playback_error = Some(err);
            }
        }
    }

    fn on_watch_loaded(&mut self, queue: &mut QueueState, video_id: &str, watch: WatchInfo) {
        let is_live = watch.is_live;
        let playlist_items = watch.playlist.as_ref().map(|p| (p.id.clone(), p.items.clone()));

        if let Some(active) = queue.active.as_mut() {
            let enriched =
                enrich_video_item(&active.video, video_id, Some(&watch), active.stream.as_deref());
            active.video = enriched.clone();
            active.watch = Some(Arc::new(watch));
            if let Some(slot) = queue.queue.iter_mut().find(|v| v.id == video_id) {
                *slot = enriched;
            }
            if !queue.queue_user_modified
                && let Some((pl_id, items)) = playlist_items
                && (active.playlist_id.as_deref() == Some(pl_id.as_str())
                    || queue.queue.len() <= 1)
            {
                queue.sync_playlist_queue(items, video_id);
            }
        }

        if is_live && (self.selected_speed - 1.0).abs() > 0.005 {
            self.selected_speed = 1.0;
            if let Some(eng) = &self.engine {
                eng.set_speed(1.0);
            }
        }
    }

    fn load_online_media_with_pos(
        &mut self,
        svc: &AppServices,
        queue: &QueueState,
        settings: &Settings,
        start_secs: Option<f64>,
        paused: bool,
    ) {
        let Some(active) = queue.active.as_ref() else {
            return;
        };
        let Some(stream) = active.stream.as_deref() else {
            return;
        };
        let is_live = active_is_live(active);

        let Some(target) = resolve_online_playback(
            &svc.proxy,
            stream,
            self.selected_quality,
            self.selected_audio.as_deref(),
            queue.audio_only,
            settings,
            self.force_skip_hls,
            self.fallback_codec_override.as_deref(),
        ) else {
            self.playback_error = Some("Unable to load video stream".to_string());
            return;
        };

        self.playback_stats = Some(PlaybackStats {
            mode_label: target.mode_label.to_string(),
            source_label: format_stream_source(stream.source).to_string(),
            resolution_label: target.resolution_label,
            codecs_label: target.codecs_label,
        });

        let sub_url = self
            .selected_caption
            .and_then(|i| self.captions.get(i))
            .map(|c| c.proxy_url.clone());

        self.dispatch_load_media(
            target.video_url,
            target.audio_url,
            sub_url,
            start_secs.filter(|&s| s > 0.5 && !is_live),
            paused,
            is_live,
            queue.audio_only,
            settings,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_load_media(
        &mut self,
        url: String,
        audio_url: Option<String>,
        subtitle_url: Option<String>,
        start_secs: Option<f64>,
        paused: bool,
        is_live: bool,
        audio_only: bool,
        settings: &Settings,
    ) {
        self.load_gen = self.load_gen.wrapping_add(1);
        let eff_speed = if is_live {
            1.0
        } else {
            self.selected_speed.clamp(0.25, 3.0)
        };
        let req = LoadMediaRequest {
            url,
            audio_url,
            subtitle_url,
            start_secs,
            paused,
            volume: self.volume,
            muted: self.muted || self.sb_muted_active,
            speed: eff_speed,
            is_live,
            audio_only,
            caption_font_size: settings.caption_font_size,
            caption_bg_opacity: settings.caption_bg_opacity,
            load_gen: self.load_gen,
        };
        self.last_load_req = Some(req.clone());
        if let Some(eng) = &self.engine {
            eng.load_media(req);
        }
    }

    fn replay_last_media(&mut self, start_secs: Option<f64>, paused: bool) -> bool {
        let Some(mut req) = self.last_load_req.clone() else {
            return false;
        };
        self.load_gen = self.load_gen.wrapping_add(1);
        req.start_secs = start_secs.filter(|&s| s > 0.5 && !req.is_live);
        req.paused = paused;
        req.volume = self.volume;
        req.muted = self.muted || self.sb_muted_active;
        req.speed = if req.is_live {
            1.0
        } else {
            self.selected_speed.clamp(0.25, 3.0)
        };
        req.caption_font_size = self.last_caption_style.0;
        req.caption_bg_opacity = self.last_caption_style.1;
        req.load_gen = self.load_gen;
        self.last_load_req = Some(req.clone());
        if let Some(eng) = &self.engine {
            eng.load_media(req);
            true
        } else {
            false
        }
    }

    fn handle_eof(
        &mut self,
        svc: &AppServices,
        settings: &Settings,
        nav: &mut NavState,
        queue: &mut QueueState,
    ) {
        if let Some(vid) = queue.active_video_id() {
            svc.store.clear_playback_progress(&vid);
            self.last_saved_pos = 0.0;
        }
        self.finish_watchtime();

        if self.sleep_timer_end_of_video {
            self.sleep_timer_end_of_video = false;
            self.sleep_preset = SleepTimerPreset::Off;
            self.set_paused(true);
            self.set_osd(tr(&settings.ui_language, "Sleep timer paused playback"));
            return;
        }

        if queue.loop_playback || queue.repeat_mode == 2 {
            self.sb_skipped_uuids.clear();
            self.sb_unmuted_uuids.clear();
            if !self.replay_last_media(None, false) {
                self.seek_to(0.0, queue);
                self.set_paused(false);
            } else {
                let snap = Arc::make_mut(&mut self.snap);
                snap.time_pos = 0.0;
                snap.paused = false;
                snap.eof_reached = false;
            }
            return;
        }

        if matches!(nav.current(), Route::Shorts { .. }) {
            if settings.shorts_autoadvance {
                self.shorts_nav_delta += 1;
            }
            return;
        }

        if let Some((_, next_v, _)) =
            queue.next_candidate(settings.autoplay_next, settings.hide_shorts)
        {
            self.upnext_countdown = Some(UpNextCountdown {
                video: next_v,
                started_at: Instant::now(),
                total_secs: UPNEXT_COUNTDOWN_SECS,
            });
        }
    }

    fn handle_playback_error(
        &mut self,
        svc: &AppServices,
        settings: &Settings,
        queue: &mut QueueState,
        err_msg: String,
        is_decode: bool,
    ) {
        let active_stream_info = if !self.offline_mode {
            queue.active.as_ref().and_then(|a| {
                let live = active_is_live(a);
                a.stream
                    .as_ref()
                    .map(|s| (a.video.id.clone(), s.source, Arc::clone(s), live))
            })
        } else {
            None
        };

        let Some((vid, cur_source, cur_stream, is_live)) = active_stream_info else {
            self.loading = false;
            self.playback_error = Some(err_msg);
            return;
        };

        let resume_t = self.current_time();
        let preserve_pos = (!is_live && resume_t > 1.0).then_some(resume_t);

        // Step 1: On decode error, force H.264 codec override first.
        if is_decode {
            let current_is_h264 = self.playback_stats.as_ref().is_some_and(|st| {
                let c = st.codecs_label.to_ascii_lowercase();
                c.contains("avc1") || c.contains("avc3") || c == "h264"
            });
            if self.fallback_codec_override.as_deref() != Some("h264")
                && !current_is_h264
                && stream_has_h264_option(&cur_stream, self.force_skip_hls)
            {
                self.fallback_codec_override = Some("h264".to_string());
                self.load_online_media_with_pos(svc, queue, settings, preserve_pos, false);
                return;
            }
        }

        // Step 2: Skip HLS to direct DASH/Muxed on current stream only if it actually has non-HLS direct formats.
        if !self.force_skip_hls
            && !cur_stream.hls_only
            && cur_stream.hls_url.is_some()
            && stream_has_direct_formats(&cur_stream, queue.audio_only)
        {
            self.force_skip_hls = true;
            if let Some(eng) = &self.engine {
                eng.stop();
            }
            svc.proxy.clear_remote_entries();
            let mut caps = build_caption_entries(&svc.proxy, &cur_stream);
            if let Some(tlang) = self.translate_lang.as_deref() {
                caps = rebuild_caption_urls(&svc.proxy, &caps, tlang);
            }
            self.captions = caps;
            self.storyboard_sheets.clear();
            self.storyboard_registered = false;
            self.load_online_media_with_pos(svc, queue, settings, preserve_pos, false);
            return;
        }

        // Step 3: Same-source refresh or exclude StreamSource up to 8 sources.
        // Allow one same-source refresh on mid-playback HTTP 403/410 (e.g. expired ~30m HLS token or IP change),
        // while skipping redundant refreshes when upstream rejects a stream before playback starts.
        let is_http_rejected = err_msg.contains("403") || err_msg.contains("410");
        let was_playing =
            preserve_pos.is_some() || self.snap.file_loaded || self.ever_loaded_current;
        let do_same_source_refresh = !is_decode
            && (!is_http_rejected || was_playing || self.pending_net_refresh)
            && (self.pending_net_refresh || !self.same_source_refreshed);
        let can_fallback = self.failed_sources.len() < 8 || do_same_source_refresh;

        if !can_fallback {
            self.loading = false;
            self.playback_error = Some(err_msg);
            return;
        }

        if let Some(pos) = preserve_pos {
            queue.initial_seek = Some(pos);
        }
        if is_decode {
            self.fallback_codec_override = Some("h264".to_string());
        }
        self.pending_net_refresh = false;
        self.force_skip_hls = false;
        if let Some(eng) = &self.engine {
            eng.stop();
        }
        svc.proxy.clear_remote_entries();

        let excluded = if do_same_source_refresh {
            self.same_source_refreshed = true;
            self.failed_sources.clone()
        } else {
            if !self.failed_sources.contains(&cur_source) {
                self.failed_sources.push(cur_source);
            }
            self.failed_sources.clone()
        };

        let epoch = queue.load_epoch;
        self.fallback_in_flight = true;
        self.fallback_epoch = epoch;
        self.fallback_track_gen = self.track_switch_gen;
        self.playback_error = None;

        let svc_fb = svc.clone();
        svc.rt.clone().spawn(async move {
            svc_fb.yt.invalidate_stream(&vid);
            let final_res = match svc_fb.yt.get_streams_excluding(&vid, &excluded).await {
                Ok(s) => Ok(s),
                Err(err) => {
                    let text = err.to_string();
                    let trimmed = text.trim();
                    let generic = trimmed.is_empty()
                        || trimmed.starts_with("Unable to load video stream");
                    let msg = if trimmed.is_empty() || (generic && !err_msg.trim().is_empty()) {
                        err_msg
                    } else {
                        text
                    };
                    Err(msg)
                }
            };
            if svc_fb.yt.take_auth_dirty() {
                sync_auth_dirty(&svc_fb);
            }
            svc_fb.emit(AppEvent::FallbackStreamsLoaded {
                epoch,
                source_excluded: cur_source,
                res: final_res.map(Box::new),
            });
        });
    }

    fn tick_sponsorblock(
        &mut self,
        svc: &AppServices,
        settings: &Settings,
        segments: &[SponsorSegment],
        cur: f64,
    ) {
        // Auto-skip check (once per UUID).
        for seg in segments {
            if seg.action == "poi" || seg.action == "full" || seg.end <= seg.start + 0.15 {
                continue;
            }
            if effective_sb_action(seg, settings) == Some("skip")
                && cur >= seg.start
                && cur < seg.end - 0.15
                && !self.sb_skipped_uuids.contains(&seg.uuid)
            {
                self.sb_skipped_uuids.insert(seg.uuid.clone());
                Arc::make_mut(&mut self.snap).time_pos = seg.end;
                if let Some(eng) = &self.engine {
                    eng.seek_absolute(seg.end);
                }
                self.sb_toast = Some(SbSkipToast {
                    uuid: seg.uuid.clone(),
                    category_name: sponsor_category_name(&seg.category).to_string(),
                    from_secs: seg.start,
                    created_at: Instant::now(),
                    vote_status: None,
                });
                if !seg.uuid.is_empty() {
                    let services = svc.services.clone();
                    let server = settings.sponsorblock_server.clone();
                    let uuid = seg.uuid.clone();
                    svc.rt.clone().spawn(async move {
                        services.sponsor_viewed(&server, &uuid).await;
                    });
                }
                break;
            }
        }

        // Auto-mute check (restores prior user mute state when leaving segment).
        let active_mute_seg = segments.iter().find(|seg| {
            seg.action != "poi"
                && seg.action != "full"
                && seg.end > seg.start + 0.15
                && effective_sb_action(seg, settings) == Some("mute")
                && cur >= seg.start
                && cur < seg.end - 0.15
                && !self.sb_unmuted_uuids.contains(&seg.uuid)
        });

        if let Some(seg) = active_mute_seg {
            self.sb_active_mute_uuid = Some(seg.uuid.clone());
            if !self.sb_muted_active {
                self.sb_user_muted_before = self.muted;
                self.sb_muted_active = true;
                if !self.muted
                    && let Some(eng) = &self.engine
                {
                    eng.set_mute(true);
                }
            }
        } else if self.sb_muted_active {
            self.sb_muted_active = false;
            self.sb_active_mute_uuid = None;
            self.muted = self.sb_user_muted_before;
            if let Some(eng) = &self.engine {
                eng.set_mute(self.muted);
            }
        }
    }

    fn send_watchtime_progress(
        &mut self,
        svc: &AppServices,
        vid: &str,
        secs: f64,
        dur: f64,
        playing: bool,
    ) {
        if self.wt_video_id.as_deref() != Some(vid) {
            self.finish_watchtime();
            let (tx, rx) = mpsc::unbounded_channel();
            let yt = svc.yt.clone();
            let store = Arc::clone(&svc.store);
            let vid_owned = vid.to_string();
            svc.rt.clone().spawn(async move {
                run_watchtime_loop(yt, store, vid_owned, dur, rx).await;
            });
            self.wt_tx = Some(tx);
            self.wt_video_id = Some(vid.to_string());
            self.wt_last_sent = None;
            self.wt_last_playing = !playing;
        }

        let should_send = playing != self.wt_last_playing
            || self
                .wt_last_sent
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
        if should_send && let Some(tx) = &self.wt_tx {
            let _ = tx.send(WatchtimeEvent::Progress { secs, dur, playing });
            self.wt_last_sent = Some(Instant::now());
            self.wt_last_playing = playing;
        }
    }

    fn finish_watchtime(&mut self) {
        if let Some(tx) = self.wt_tx.take() {
            let _ = tx.send(WatchtimeEvent::Finish {
                secs: self.current_time(),
            });
        }
        self.wt_video_id = None;
        self.wt_last_sent = None;
    }

    fn reset_all_session_state(&mut self) {
        self.last_load_req = None;
        self.loading = false;
        self.playback_error = None;
        self.playback_stats = None;
        self.offline_mode = false;
        self.current_video_id.clear();
        self.quality_options.clear();
        self.audio_options.clear();
        self.captions.clear();
        self.selected_caption = None;
        self.last_caption = None;
        self.translate_lang = None;
        self.storyboard_sheets.clear();
        self.storyboard_registered = false;
        self.failed_sources.clear();
        self.same_source_refreshed = false;
        self.ever_loaded_current = false;
        self.tried_full_refresh_reset = false;
        self.force_skip_hls = false;
        self.fallback_codec_override = None;
        self.fallback_in_flight = false;
        self.pending_net_refresh = false;
        self.playing_since = None;
        self.last_progress_save = None;
        self.last_saved_pos = 0.0;
        self.sb_skipped_uuids.clear();
        self.sb_unmuted_uuids.clear();
        self.sb_muted_active = false;
        self.sb_active_mute_uuid = None;
        self.sb_toast = None;
        self.sb_manual_vote_status = None;
        self.sb_submit_open = false;
        self.sb_mark_start = None;
        self.sb_mark_end = None;
        self.sb_submitting = false;
        self.sb_submit_msg = None;
        self.upnext_countdown = None;
        self.show_settings = false;
        self.scrub_frac = None;
        self.hover_frac = None;
        self.stage_swipe = None;
        self.pending_single_click = None;
        self.controls_visible = true;
        self.controls_last_active = Instant::now();
    }

    // -----------------------------------------------------------------------
    // Helpers called by widget.rs & shortcuts
    // -----------------------------------------------------------------------

    pub(crate) fn toggle_fullscreen(
        &mut self,
        ctx: &egui::Context,
        settings: &Settings,
        queue: &mut QueueState,
    ) {
        let next_fs = !queue.is_fullscreen;
        if next_fs && queue.pip_window {
            self.exit_pip_window(ctx, settings, queue);
        }
        queue.is_fullscreen = next_fs;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(next_fs));
    }

    pub(crate) fn toggle_pip_window(
        &mut self,
        ctx: &egui::Context,
        settings: &Settings,
        queue: &mut QueueState,
    ) {
        if queue.pip_window {
            self.exit_pip_window(ctx, settings, queue);
        } else {
            if queue.is_fullscreen {
                queue.is_fullscreen = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }
            let cur_size = ctx.input(|i| {
                i.viewport()
                    .inner_rect
                    .map(|r| (r.width().round() as u32, r.height().round() as u32))
            });
            self.pre_pip_size = cur_size.or(Some((settings.window_width, settings.window_height)));
            queue.pip_window = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::AlwaysOnTop,
            ));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(480.0, 270.0)));
        }
    }

    pub(crate) fn exit_pip_window(
        &mut self,
        ctx: &egui::Context,
        settings: &Settings,
        queue: &mut QueueState,
    ) {
        queue.pip_window = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
            egui::WindowLevel::Normal,
        ));
        let (w, h) = self
            .pre_pip_size
            .take()
            .unwrap_or((settings.window_width, settings.window_height));
        let restore_w = w.max(960) as f32;
        let restore_h = h.max(600) as f32;
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
            restore_w, restore_h,
        )));
    }

    pub(crate) fn toggle_miniplayer(
        &mut self,
        ctx: &egui::Context,
        nav: &mut NavState,
        queue: &mut QueueState,
    ) {
        if matches!(nav.current(), Route::Watch { .. } | Route::Shorts { .. }) {
            if queue.force_mini && matches!(nav.current(), Route::Watch { .. }) {
                queue.force_mini = false;
            } else {
                if queue.is_fullscreen {
                    queue.is_fullscreen = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
                queue.force_mini = false;
                nav.minimize_to_previous_or_home();
            }
        } else if let Some(active) = queue.active.as_ref() {
            if queue.is_fullscreen {
                queue.is_fullscreen = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }
            let vid = active.video.id.clone();
            let pl = active.playlist_id.clone();
            queue.force_mini = false;
            nav.navigate(Route::Watch {
                video_id: vid,
                playlist_id: pl,
                start_secs: None,
            });
        }
    }

    pub(crate) fn play_next_track(
        &mut self,
        settings: &Settings,
        nav: &mut NavState,
        queue: &mut QueueState,
    ) {
        self.cancel_upnext();
        let was_mini = queue.force_mini;
        if let Some(next) = queue.advance_next(true, settings.hide_shorts)
            && matches!(nav.current(), Route::Watch { .. })
        {
            if was_mini {
                queue.force_mini = true;
            }
            let next_pl = queue.active.as_ref().and_then(|a| a.playlist_id.clone());
            nav.navigate(Route::Watch {
                video_id: next.id,
                playlist_id: next_pl,
                start_secs: None,
            });
        }
    }

    pub(crate) fn play_prev_track(&mut self, nav: &mut NavState, queue: &mut QueueState) {
        self.cancel_upnext();
        let was_mini = queue.force_mini;
        if let Some(prev) = queue.step_prev()
            && matches!(nav.current(), Route::Watch { .. })
        {
            if was_mini {
                queue.force_mini = true;
            }
            let prev_pl = queue.active.as_ref().and_then(|a| a.playlist_id.clone());
            nav.navigate(Route::Watch {
                video_id: prev.id,
                playlist_id: prev_pl,
                start_secs: None,
            });
        }
    }

    pub(crate) fn advance_upnext(
        &mut self,
        settings: &Settings,
        nav: &mut NavState,
        queue: &mut QueueState,
    ) {
        self.cancel_upnext();
        let was_mini = queue.force_mini;
        if let Some(next) = queue.advance_next(settings.autoplay_next, settings.hide_shorts)
            && matches!(nav.current(), Route::Watch { .. })
        {
            if was_mini {
                queue.force_mini = true;
            }
            let next_pl = queue.active.as_ref().and_then(|a| a.playlist_id.clone());
            nav.navigate(Route::Watch {
                video_id: next.id,
                playlist_id: next_pl,
                start_secs: None,
            });
        }
    }

    pub(crate) fn cancel_upnext(&mut self) {
        self.upnext_countdown = None;
    }

    pub(crate) fn set_sleep_timer(&mut self, preset: SleepTimerPreset) {
        self.sleep_preset = preset;
        match preset {
            SleepTimerPreset::Off => {
                self.sleep_timer_end = None;
                self.sleep_timer_end_of_video = false;
            }
            SleepTimerPreset::EndOfVideo => {
                self.sleep_timer_end = None;
                self.sleep_timer_end_of_video = true;
            }
            SleepTimerPreset::Mins15 => {
                self.sleep_timer_end = Some(now_unix() + 15 * 60);
                self.sleep_timer_end_of_video = false;
            }
            SleepTimerPreset::Mins30 => {
                self.sleep_timer_end = Some(now_unix() + 30 * 60);
                self.sleep_timer_end_of_video = false;
            }
            SleepTimerPreset::Mins45 => {
                self.sleep_timer_end = Some(now_unix() + 45 * 60);
                self.sleep_timer_end_of_video = false;
            }
            SleepTimerPreset::Mins60 => {
                self.sleep_timer_end = Some(now_unix() + 60 * 60);
                self.sleep_timer_end_of_video = false;
            }
        }
    }

    pub(crate) fn unskip_sb_toast(&mut self, queue: &QueueState) {
        if let Some(toast) = self.sb_toast.take() {
            self.seek_to(toast.from_secs, queue);
        }
    }

    pub(crate) fn vote_sb_segment(
        &mut self,
        svc: &AppServices,
        settings: &mut Settings,
        uuid: String,
        up: bool,
    ) {
        if uuid.is_empty() {
            return;
        }
        let user_id = ensure_sb_user_id(svc, settings);
        let svc_v = svc.clone();
        let server = settings.sponsorblock_server.clone();
        let lang = settings.ui_language.clone();
        svc.rt.clone().spawn(async move {
            let msg = match svc_v
                .services
                .sponsor_vote(&server, &uuid, &user_id, up)
                .await
            {
                Ok(()) => tr(&lang, if up { "Upvoted" } else { "Downvoted" }).to_string(),
                Err(e) => e.to_string(),
            };
            svc_v.emit(AppEvent::Custom(Box::new(
                PlayerInternalEvent::SbVoteResult { uuid, msg },
            )));
        });
    }

    pub(crate) fn submit_sb_segment(
        &mut self,
        svc: &AppServices,
        settings: &mut Settings,
        queue: &QueueState,
    ) {
        let (Some(start), Some(end)) = (self.sb_mark_start, self.sb_mark_end) else {
            return;
        };
        if self.sb_submitting || self.current_video_id.is_empty() {
            return;
        }
        let user_id = ensure_sb_user_id(svc, settings);
        self.sb_submitting = true;
        self.sb_submit_msg = None;

        let svc_s = svc.clone();
        let vid = self.current_video_id.clone();
        let cat = self.sb_submit_cat.clone();
        let server = settings.sponsorblock_server.clone();
        let cats = active_sb_categories(settings);
        let epoch = queue.load_epoch;
        let lang = settings.ui_language.clone();

        svc.rt.clone().spawn(async move {
            match svc_s
                .services
                .sponsor_submit(&server, &vid, start, end, &cat, "skip", &user_id)
                .await
            {
                Ok(()) => {
                    svc_s.emit(AppEvent::Custom(Box::new(
                        PlayerInternalEvent::SbSubmitResult {
                            epoch,
                            ok: true,
                            msg: tr(&lang, "Submitted").to_string(),
                        },
                    )));
                    if !cats.is_empty()
                        && let Ok(segments) = svc_s
                            .services
                            .sponsor_segments(&vid, &server, &cats)
                            .await
                    {
                        svc_s.emit(AppEvent::SponsorSegmentsLoaded { epoch, segments });
                    }
                }
                Err(err) => {
                    svc_s.emit(AppEvent::Custom(Box::new(
                        PlayerInternalEvent::SbSubmitResult {
                            epoch,
                            ok: false,
                            msg: err.to_string(),
                        },
                    )));
                }
            }
        });
    }

    pub(crate) fn ensure_storyboard_registered(
        &mut self,
        proxy: &yt_proxy::StreamProxy,
        queue: &QueueState,
    ) {
        if self.storyboard_registered {
            return;
        }
        let Some(stream) = queue.active.as_ref().and_then(|a| a.stream.as_deref()) else {
            return;
        };
        self.storyboard_registered = true;
        if stream.storyboard.is_some() {
            self.storyboard_sheets = register_storyboard_sheets(proxy, stream);
        }
    }

    pub(crate) fn manual_sb_target(
        &self,
        settings: &Settings,
        queue: &QueueState,
    ) -> Option<(String, String, f64)> {
        if !settings.sponsorblock || self.offline_mode {
            return None;
        }
        let active = queue.active.as_ref()?;
        let cur = self.current_time();
        let lang = &settings.ui_language;

        let skip_seg = active.segments.iter().find_map(|seg| {
            if seg.action == "poi" || seg.action == "full" {
                return None;
            }
            let act = settings
                .sb_actions
                .get(&seg.category)
                .map(String::as_str)
                .unwrap_or("show");
            if act == "show" && cur >= seg.start && cur < seg.end - 0.15 {
                Some((
                    seg.uuid.clone(),
                    format!("{} {}", tr(lang, "Skip"), sponsor_category_name(&seg.category)),
                    seg.end,
                ))
            } else {
                None
            }
        });

        skip_seg.or_else(|| {
            active.segments.iter().find_map(|seg| {
                if seg.action != "poi" || seg.start <= 0.5 || cur + 1.5 >= seg.start {
                    return None;
                }
                let act = settings
                    .sb_actions
                    .get(&seg.category)
                    .map(String::as_str)
                    .unwrap_or("show");
                if act != "off" {
                    Some((
                        seg.uuid.clone(),
                        tr(lang, "Jump to Highlight").to_string(),
                        seg.start,
                    ))
                } else {
                    None
                }
            })
        })
    }

    pub(crate) fn find_offline_fallback(
        &self,
        svc: &AppServices,
        vid: &str,
    ) -> Option<OfflineFallback> {
        if vid.is_empty() || self.offline_mode {
            return None;
        }
        let snaps = svc.downloads.snapshot();
        let completed: Vec<(VideoItem, OfflineEntryMeta)> = snaps
            .iter()
            .filter_map(|j| {
                if j.status != DownloadStatus::Completed {
                    return None;
                }
                let p = PathBuf::from(j.path.as_deref()?);
                if !p.exists() {
                    return None;
                }
                let sub = j.subtitle_path.as_deref().and_then(|sp| {
                    let sub_p = PathBuf::from(sp);
                    sub_p
                        .is_file()
                        .then(|| (sub_p, j.subtitle_lang.clone().unwrap_or_default()))
                });
                Some((j.video.clone(), (p, j.is_hls_bundle, sub)))
            })
            .collect();

        let (video, (path, is_hls, sub)) =
            completed.iter().find(|(v, _)| v.id == vid)?.clone();
        Some((video, path, is_hls, sub, completed))
    }

    fn seek_chapter(&mut self, forward: bool, queue: &QueueState) {
        let mut chapters = queue
            .active
            .as_ref()
            .and_then(|a| a.watch.as_ref())
            .map(|w| w.chapters.clone())
            .unwrap_or_default();
        if chapters.is_empty() {
            return;
        }
        chapters.sort_by(|a, b| a.start.total_cmp(&b.start));
        let cur = self.current_time();
        let cur_idx = chapters.iter().rposition(|c| c.start <= cur + 0.5);
        let target = if !forward {
            match cur_idx {
                Some(idx) if cur - chapters[idx].start > 3.0 => Some(&chapters[idx]),
                Some(idx) => Some(&chapters[idx.saturating_sub(1)]),
                None => chapters.first(),
            }
        } else {
            match cur_idx {
                Some(idx) => chapters.get(idx + 1),
                None => chapters.iter().find(|c| c.start > cur + 0.5),
            }
        };
        if let Some(ch) = target {
            let start = ch.start.max(0.0);
            self.seek_to(start, queue);
            let label = if !ch.title.is_empty() {
                ch.title.clone()
            } else {
                format_duration(start as u64)
            };
            self.set_osd(label);
        }
    }
}

// ---------------------------------------------------------------------------
// Pure playback helpers
// ---------------------------------------------------------------------------

pub(crate) fn active_is_live(a: &ActiveMedia) -> bool {
    a.video.is_live
        || a.stream.as_deref().is_some_and(|s| s.is_live)
        || a.watch.as_deref().is_some_and(|w| w.is_live)
}

pub(crate) fn active_chapter_title(watch: Option<&WatchInfo>, secs: f64) -> Option<&str> {
    watch
        .and_then(|w| {
            w.chapters
                .iter()
                .filter(|c| c.start <= secs + 0.5)
                .max_by(|a, b| a.start.total_cmp(&b.start))
                .map(|c| c.title.as_str())
        })
        .filter(|t| !t.is_empty())
}

pub(crate) fn is_terminal_unavailable_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("this video is unavailable")
        || lower.contains("private video")
        || lower.contains("video removed")
        || lower.contains("members-only")
}

pub(crate) fn is_auth_required_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("sign in")
        || lower.contains("login")
        || lower.contains("age")
        || lower.contains("members-only")
        || lower.contains("private")
}

fn ensure_sb_user_id(svc: &AppServices, settings: &mut Settings) -> String {
    if !settings.sb_user_id.trim().is_empty() {
        return settings.sb_user_id.clone();
    }
    let id = new_sb_user_id();
    let updated = svc.apply_settings(|s| {
        if s.sb_user_id.trim().is_empty() {
            s.sb_user_id = id.clone();
        }
    });
    *settings = updated;
    settings.sb_user_id.clone()
}

fn sync_auth_dirty(svc: &AppServices) {
    let sess = svc.yt.auth_session();
    let signed = svc.yt.is_signed_in();
    let studio = svc.yt.studio_oauth();
    let _ = svc
        .store
        .account_sync_active(if signed { Some(&sess) } else { None }, studio.as_ref());
    svc.sync_caption_cookie();
    svc.emit(AppEvent::AuthRefreshed);
}

fn active_sb_categories(st: &Settings) -> Vec<String> {
    let mut cats: Vec<String> = st
        .sb_actions
        .iter()
        .filter(|(_, act)| act.as_str() != "off")
        .map(|(cat, _)| cat.clone())
        .collect();
    cats.sort();
    cats
}

fn effective_sb_action<'a>(seg: &SponsorSegment, st: &Settings) -> Option<&'a str> {
    let act = st
        .sb_actions
        .get(&seg.category)
        .map(String::as_str)
        .unwrap_or("show");
    match act {
        "skip" => {
            if seg.action == "mute" {
                Some("mute")
            } else {
                Some("skip")
            }
        }
        "mute" => Some("mute"),
        _ => None,
    }
}

fn build_caption_entries(proxy: &yt_proxy::StreamProxy, stream: &StreamInfo) -> Vec<CaptionEntry> {
    stream
        .captions
        .iter()
        .map(|c| {
            let base_url = if c.base_url.is_empty() {
                c.url.clone()
            } else {
                c.base_url.clone()
            };
            CaptionEntry {
                name: c.name.clone(),
                lang: c.lang.clone(),
                auto: c.auto,
                base_url,
                is_translatable: c.is_translatable,
                proxy_url: proxy.register_caption(&c.url),
            }
        })
        .collect()
}

fn rebuild_caption_urls(
    proxy: &yt_proxy::StreamProxy,
    caps: &[CaptionEntry],
    tlang: &str,
) -> Vec<CaptionEntry> {
    let tlang_opt = (!tlang.is_empty()).then_some(tlang);
    caps.iter()
        .map(|c| {
            let mut next = c.clone();
            if c.is_translatable && !c.base_url.is_empty() {
                let target_url = build_timedtext_url(&c.base_url, "vtt", tlang_opt);
                next.proxy_url = proxy.register_caption(&target_url);
            }
            next
        })
        .collect()
}

fn canonical_lang(code: &str) -> String {
    code.trim().replace('_', "-").to_ascii_lowercase()
}

fn caption_matches_lang(cap_lang: &str, target: &str) -> Option<u8> {
    let c = canonical_lang(cap_lang);
    let t = canonical_lang(target);
    if c.is_empty() || t.is_empty() {
        return None;
    }
    if c == t {
        return Some(0);
    }
    if c.starts_with(&format!("{t}-")) || t.starts_with(&format!("{c}-")) {
        return Some(1);
    }
    let cp = c.split('-').next().unwrap_or("");
    let tp = t.split('-').next().unwrap_or("");
    if !cp.is_empty() && cp == tp {
        return Some(2);
    }
    None
}

fn pick_preferred_caption(
    caps: &[CaptionEntry],
    pref_lang: &str,
    ui_lang: &str,
    content_lang: &str,
) -> Option<usize> {
    if caps.is_empty() {
        return None;
    }
    for cand in [pref_lang, ui_lang, content_lang, "en"] {
        if cand.trim().is_empty() {
            continue;
        }
        let best = caps
            .iter()
            .enumerate()
            .filter_map(|(idx, c)| {
                caption_matches_lang(&c.lang, cand).map(|tier| (c.auto, tier, idx))
            })
            .min_by_key(|&(auto, tier, idx)| (auto, tier, idx));
        if let Some((_, _, idx)) = best {
            return Some(idx);
        }
    }
    caps.iter().position(|c| !c.auto).or(Some(0))
}

fn format_stream_source(src: StreamSource) -> &'static str {
    match src {
        StreamSource::VisionOs => "VisionOS",
        StreamSource::Ios => "iOS",
        StreamSource::IosProducer => "iOS Producer",
        StreamSource::AndroidVr => "Android VR",
        StreamSource::Android => "Android",
        StreamSource::TvHtml5 => "TV HTML5",
        StreamSource::WebSafari => "Web (Safari)",
        StreamSource::Mweb => "Mobile Web",
        StreamSource::WebAuthed => "Web (Signed in)",
    }
}

fn infer_offline_mime(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".aac") {
        "audio/aac"
    } else if lower.ends_with(".m4a") {
        "audio/mp4"
    } else if lower.ends_with(".webm") {
        "video/webm"
    } else {
        "video/mp4"
    }
}

fn resume_position(
    is_short: bool,
    is_live: bool,
    enabled: bool,
    local_progress: Option<(f64, f64)>,
    remote_watched_pct: Option<u8>,
    duration_secs: Option<u64>,
) -> f64 {
    if !enabled || is_short || is_live {
        return 0.0;
    }
    if let Some((pos, saved_dur)) = local_progress
        && pos.is_finite()
        && pos > 5.0
    {
        let eff_dur = duration_secs
            .map(|d| d as f64)
            .filter(|d| *d > 0.0)
            .or_else(|| (saved_dur.is_finite() && saved_dur > 0.0).then_some(saved_dur));
        if let Some(d) = eff_dur {
            if d >= 15.0 && pos < d * 0.95 {
                return pos;
            }
        } else {
            return pos;
        }
    }
    if let (Some(pct), Some(d)) = (remote_watched_pct, duration_secs)
        && (2..=95).contains(&pct)
        && d >= 15
    {
        return (d as f64) * (pct as f64 / 100.0);
    }
    0.0
}

fn is_media_decode_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("decode")
        || lower.contains("codec")
        || lower.contains("unsupported")
        || lower.contains("unknown format")
        || lower.contains("hwdec")
}

fn stream_has_h264_option(stream: &StreamInfo, skip_hls: bool) -> bool {
    if !skip_hls && stream.hls_url.is_some() {
        if let Some((_, ref manifest)) = stream.hls_master_manifest {
            let lower = manifest.to_ascii_lowercase();
            return lower.contains("avc1") || lower.contains("avc3");
        }
        return stream.video.iter().any(|f| {
            let c = f.codecs.to_ascii_lowercase();
            c.contains("avc1") || c.contains("avc3")
        });
    }
    stream.video.iter().chain(stream.muxed.iter()).any(|f| {
        if f.url.is_empty() {
            return false;
        }
        let c = f.codecs.to_ascii_lowercase();
        c.contains("avc1") || c.contains("avc3") || c.is_empty()
    })
}

fn stream_has_direct_formats(stream: &StreamInfo, audio_only: bool) -> bool {
    if stream.hls_only {
        return false;
    }
    let is_direct = |f: &yt_core::StreamFormat| {
        !f.url.is_empty()
            && !f.url.contains("manifest.googlevideo.com")
            && !f.url.ends_with(".m3u8")
    };
    if audio_only {
        stream.audio.iter().any(is_direct) || stream.muxed.iter().any(is_direct)
    } else {
        stream.video.iter().any(is_direct) || stream.muxed.iter().any(is_direct)
    }
}

fn enrich_video_item(
    base: &VideoItem,
    vid: &str,
    watch: Option<&WatchInfo>,
    stream: Option<&StreamInfo>,
) -> VideoItem {
    let mut item = base.clone();
    item.id = vid.to_string();
    if item.thumbnail.is_empty() {
        item.thumbnail = default_thumb(vid);
    }
    if let Some(w) = watch {
        if !w.title.is_empty() {
            item.title = w.title.clone();
        }
        if !w.channel.name.is_empty() {
            item.channel_name = w.channel.name.clone();
        }
        if !w.channel.id.is_empty() {
            item.channel_id = Some(w.channel.id.clone());
        }
        if w.channel.avatar.is_some() {
            item.channel_avatar = w.channel.avatar.clone();
        }
        if !w.views_text.is_empty() {
            item.views_text = Some(w.views_text.clone());
        }
        if !w.date_text.is_empty() {
            item.published_text = Some(w.date_text.clone());
        }
        item.is_live = item.is_live || w.is_live;
    }
    if let Some(s) = stream {
        if item.title.is_empty() && !s.title.is_empty() {
            item.title = s.title.clone();
        }
        if item.channel_name.is_empty() && !s.author.is_empty() {
            item.channel_name = s.author.clone();
        }
        if item.channel_id.is_none() && !s.channel_id.is_empty() {
            item.channel_id = Some(s.channel_id.clone());
        }
        if s.length_secs > 0 {
            item.duration_secs = Some(s.length_secs);
            item.duration_text = Some(format_duration(s.length_secs));
        }
        item.is_live = item.is_live || s.is_live;
    }
    if item.title.is_empty() {
        item.title = vid.to_string();
    }
    item
}

fn compute_quality_options(stream: &StreamInfo) -> Vec<u32> {
    let mut opts: Vec<u32> = stream
        .video
        .iter()
        .map(fmt_class)
        .filter(|&h| h > 0)
        .collect();
    if opts.is_empty() {
        for m in &stream.muxed {
            let h = fmt_class(m);
            if h > 0 {
                opts.push(h);
            }
        }
    }
    opts.sort_unstable_by(|a, b| b.cmp(a));
    opts.dedup();
    opts
}

fn compute_audio_options(stream: &StreamInfo) -> Vec<String> {
    let mut opts = Vec::new();
    for a in &stream.audio {
        if let Some(lang) = &a.audio_language
            && !opts.contains(lang)
        {
            opts.push(lang.clone());
        }
    }
    opts
}

fn register_storyboard_sheets(proxy: &yt_proxy::StreamProxy, stream: &StreamInfo) -> Vec<String> {
    let Some(sb) = &stream.storyboard else {
        return Vec::new();
    };
    if sb.count == 0 || sb.cols == 0 || sb.rows == 0 {
        return Vec::new();
    }
    let per = sb.cols * sb.rows;
    let num_sheets = sb.count.div_ceil(per).min(512);
    (0..num_sheets)
        .map(|idx| {
            let raw = sb.url_template.replace("$M", &idx.to_string());
            proxy.register_pass(&raw)
        })
        .collect()
}

fn format_fmt_res(f: &StreamFormat) -> String {
    if f.width > 0 && f.height > 0 {
        if f.fps > 0 {
            format!("{}x{} @ {}fps", f.width, f.height, f.fps)
        } else {
            format!("{}x{}", f.width, f.height)
        }
    } else {
        let h = fmt_class(f);
        if h > 0 {
            format!("{h}p")
        } else {
            "Auto".to_string()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_online_playback(
    proxy: &yt_proxy::StreamProxy,
    stream: &StreamInfo,
    q: u32,
    audio: Option<&str>,
    audio_only: bool,
    st: &Settings,
    skip_hls: bool,
    codec_override: Option<&str>,
) -> Option<OnlinePlaybackTarget> {
    let ua = stream.source.user_agent();
    let effective_codec = codec_override.unwrap_or(&st.codec_pref);
    let mut prefs = settings_to_format_prefs(st);
    prefs.max_height = q;
    prefs.audio_lang = audio.map(str::to_string);
    if let Some(c) = codec_override {
        prefs.codec_pref = c.to_string();
    }

    if audio_only {
        let (_, a_opt) = pick_formats(stream, &prefs);
        if let Some(a_fmt) = a_opt.filter(|f| !f.url.is_empty()) {
            let codecs_label = if a_fmt.bitrate > 0 {
                format!("{} ({} kbps)", a_fmt.codecs, a_fmt.bitrate / 1000)
            } else {
                a_fmt.codecs.clone()
            };
            return Some(OnlinePlaybackTarget {
                video_url: proxy.register_stream_with_ua(
                    &a_fmt.url,
                    a_fmt.content_length,
                    &a_fmt.mime,
                    ua,
                ),
                audio_url: None,
                mode_label: "Audio Only",
                resolution_label: "Audio Only".to_string(),
                codecs_label,
            });
        }
        if !skip_hls && let Some(hls) = &stream.hls_url {
            let audio_pick = hls_audio_choice(stream, audio, st.original_audio, &st.language);
            return Some(OnlinePlaybackTarget {
                video_url: proxy.register_hls_with_full_options(
                    hls,
                    q,
                    audio_pick.as_deref(),
                    effective_codec,
                    true,
                    ua,
                    stream.hls_master_manifest.clone(),
                    yt_proxy::HlsRewriteOptions {
                        pin_single: true,
                        allow_hevc: true,
                        strict_codec: codec_override.is_some(),
                    },
                ),
                audio_url: None,
                mode_label: "Audio Only (HLS)",
                resolution_label: "Audio Only".to_string(),
                codecs_label: effective_codec.to_string(),
            });
        }
    }

    if !skip_hls && let Some(hls) = &stream.hls_url {
        let audio_pick = hls_audio_choice(stream, audio, st.original_audio, &st.language);
        return Some(OnlinePlaybackTarget {
            video_url: proxy.register_hls_with_full_options(
                hls,
                q,
                audio_pick.as_deref(),
                effective_codec,
                false,
                ua,
                stream.hls_master_manifest.clone(),
                yt_proxy::HlsRewriteOptions {
                    pin_single: true,
                    allow_hevc: true,
                    strict_codec: codec_override.is_some(),
                },
            ),
            audio_url: None,
            mode_label: "HLS",
            resolution_label: if q > 0 {
                format!("{q}p")
            } else {
                "Auto".to_string()
            },
            codecs_label: effective_codec.to_string(),
        });
    }

    let (v_opt, a_opt) = if codec_override == Some("h264") {
        let h264_videos: Vec<_> = stream
            .video
            .iter()
            .filter(|f| {
                let c = f.codecs.to_ascii_lowercase();
                c.contains("avc1") || c.contains("avc3") || c.is_empty()
            })
            .cloned()
            .collect();
        if !h264_videos.is_empty() {
            let mut filtered = stream.clone();
            filtered.video = h264_videos;
            let (v, a) = pick_formats(&filtered, &prefs);
            let v_orig = v.and_then(|vf| stream.video.iter().find(|f| f.url == vf.url));
            let a_orig = a.and_then(|af| stream.audio.iter().find(|f| f.url == af.url));
            (v_orig, a_orig)
        } else {
            pick_formats(stream, &prefs)
        }
    } else {
        pick_formats(stream, &prefs)
    };
    let muxed_max_h = stream
        .muxed
        .iter()
        .filter(|f| !f.url.is_empty())
        .map(fmt_class)
        .max()
        .unwrap_or(0);
    let v_usable = v_opt.filter(|f| !f.url.is_empty());
    let a_usable = a_opt.filter(|f| !f.url.is_empty());
    let prefer_dash = v_usable.is_some()
        && a_usable.is_some()
        && (stream.muxed.is_empty() || q == 0 || fmt_class(v_usable.unwrap()) >= muxed_max_h);

    if prefer_dash && let (Some(v), Some(a)) = (v_usable, a_usable) {
        return Some(OnlinePlaybackTarget {
            video_url: proxy.register_stream_with_ua(&v.url, v.content_length, &v.mime, ua),
            audio_url: Some(proxy.register_stream_with_ua(&a.url, a.content_length, &a.mime, ua)),
            mode_label: "DASH",
            resolution_label: format_fmt_res(v),
            codecs_label: format!("{} + {}", v.codecs, a.codecs),
        });
    }

    let muxed = stream
        .muxed
        .iter()
        .filter(|f| !f.url.is_empty() && (q == 0 || fmt_class(f) <= q))
        .max_by_key(|f| (fmt_class(f), f.bitrate))
        .or_else(|| stream.muxed.iter().find(|f| !f.url.is_empty()));
    if let Some(fmt) = muxed {
        return Some(OnlinePlaybackTarget {
            video_url: proxy.register_stream_with_ua(&fmt.url, fmt.content_length, &fmt.mime, ua),
            audio_url: None,
            mode_label: "Muxed",
            resolution_label: format_fmt_res(fmt),
            codecs_label: fmt.codecs.clone(),
        });
    }

    if let Some(v) = v_usable {
        return Some(OnlinePlaybackTarget {
            video_url: proxy.register_stream_with_ua(&v.url, v.content_length, &v.mime, ua),
            audio_url: a_usable
                .map(|a| proxy.register_stream_with_ua(&a.url, a.content_length, &a.mime, ua)),
            mode_label: if a_usable.is_some() {
                "DASH"
            } else {
                "Video Only"
            },
            resolution_label: format_fmt_res(v),
            codecs_label: match a_usable {
                Some(a) => format!("{} + {}", v.codecs, a.codecs),
                None => v.codecs.clone(),
            },
        });
    }

    a_usable.map(|a| OnlinePlaybackTarget {
        video_url: proxy.register_stream_with_ua(&a.url, a.content_length, &a.mime, ua),
        audio_url: None,
        mode_label: "Audio Only",
        resolution_label: "Audio Only".to_string(),
        codecs_label: a.codecs.clone(),
    })
}

async fn run_watchtime_loop(
    yt: yt_core::YtClient,
    store: Arc<Store>,
    vid: String,
    initial_dur: f64,
    mut rx: mpsc::UnboundedReceiver<WatchtimeEvent>,
) {
    let mut session: Option<WatchtimeSession> = None;
    let mut started = false;
    let mut last_secs = 0.0_f64;
    let mut last_ping_at: Option<Instant> = None;
    let mut last_playing = false;

    while let Some(ev) = rx.recv().await {
        match ev {
            WatchtimeEvent::Progress { secs, dur, playing } => {
                if !store.settings_snapshot().history_enabled {
                    continue;
                }
                last_secs = secs;
                if !started {
                    if !playing {
                        continue;
                    }
                    started = true;
                    let target_dur = if dur > 0.0 { dur } else { initial_dur };
                    match yt.watchtime_begin(&vid, target_dur).await {
                        Ok(s) => {
                            session = Some(s);
                            last_ping_at = Some(Instant::now());
                            last_playing = true;
                        }
                        Err(err) => {
                            tracing::debug!(video_id = %vid, error = %err, "watchtime_begin failed");
                            break;
                        }
                    }
                    continue;
                }

                let Some(sess) = session.as_mut() else {
                    continue;
                };
                let interval_secs = if sess.pings < 3 { 10 } else { 40 };
                let elapsed_ok =
                    last_ping_at.is_some_and(|t| t.elapsed().as_secs() >= interval_secs);
                let toggled = playing != last_playing;
                if (playing && elapsed_ok) || toggled {
                    if let Err(err) = yt.watchtime_ping(sess, secs, playing, false).await {
                        tracing::debug!(video_id = %vid, error = %err, "watchtime_ping failed");
                    } else {
                        last_ping_at = Some(Instant::now());
                        last_playing = playing;
                    }
                }
            }
            WatchtimeEvent::Finish { secs } => {
                let final_secs = if secs > 0.0 { secs } else { last_secs };
                if store.settings_snapshot().history_enabled
                    && let Some(mut sess) = session.take()
                {
                    let _ = yt.watchtime_ping(&mut sess, final_secs, false, true).await;
                }
                break;
            }
        }
    }

    if store.settings_snapshot().history_enabled
        && let Some(mut sess) = session.take()
    {
        let _ = yt.watchtime_ping(&mut sess, last_secs, false, true).await;
    }
}
