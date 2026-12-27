use std::ffi::{CStr, c_char, c_int};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui;
use parking_lot::Mutex;

use super::mpv_ffi::{
    MPV_END_FILE_REASON_EOF, MPV_END_FILE_REASON_ERROR, MPV_END_FILE_REASON_QUIT,
    MPV_END_FILE_REASON_STOP, MPV_ERROR_UNKNOWN_FORMAT, MPV_ERROR_UNSUPPORTED,
    MPV_ERROR_VO_INIT_FAILED, MPV_EVENT_END_FILE, MPV_EVENT_FILE_LOADED, MPV_EVENT_LOG_MESSAGE,
    MPV_EVENT_NONE, MPV_EVENT_PLAYBACK_RESTART, MPV_EVENT_PROPERTY_CHANGE, MPV_EVENT_SEEK,
    MPV_EVENT_SHUTDOWN, MPV_EVENT_START_FILE, MPV_EVENT_VIDEO_RECONFIG, MPV_FORMAT_DOUBLE,
    MPV_FORMAT_FLAG, MPV_FORMAT_INT64, MPV_FORMAT_NONE, MPV_FORMAT_STRING, MPV_LOG_LEVEL_ERROR,
    MPV_LOG_LEVEL_WARN, MpvEventEndFile, MpvEventLogMessage, MpvEventProperty, MpvHandle, MpvLib,
};

const PROP_TIME_POS: u64 = 1;
const PROP_DURATION: u64 = 2;
const PROP_PAUSE: u64 = 3;
const PROP_PAUSED_FOR_CACHE: u64 = 4;
const PROP_CORE_IDLE: u64 = 5;
const PROP_CACHE_DURATION: u64 = 6;
const PROP_VOLUME: u64 = 7;
const PROP_MUTE: u64 = 8;
const PROP_SPEED: u64 = 9;
const PROP_VIDEO_W: u64 = 10;
const PROP_VIDEO_H: u64 = 11;
const PROP_VIDEO_CODEC: u64 = 12;
const PROP_AUDIO_CODEC: u64 = 13;
const PROP_SUB_TEXT: u64 = 14;
const PROP_EOF_REACHED: u64 = 15;
const PROP_SEEKING: u64 = 16;

pub const TIME_REPAINT_NONE: u8 = 0;
pub const TIME_REPAINT_1HZ: u8 = 1;
pub const TIME_REPAINT_4HZ: u8 = 2;

#[derive(Clone, Copy)]
struct SendMpvHandle(*mut MpvHandle);

// SAFETY: Per mpv/client.h, `mpv_handle` is thread-safe for concurrent API calls
// (serialized internally by mpv core), with `mpv_wait_event` restricted to one thread.
unsafe impl Send for SendMpvHandle {}
unsafe impl Sync for SendMpvHandle {}

#[derive(Debug, Clone, Default)]
pub struct MpvSnapshot {
    pub time_pos: f64,
    pub duration: f64,
    pub paused: bool,
    pub buffering: bool,
    pub core_idle: bool,
    pub cache_duration: f64,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub video_w: i64,
    pub video_h: i64,
    pub video_codec: String,
    pub audio_codec: String,
    pub subtitle_text: String,
    pub eof_reached: bool,
    pub seeking: bool,
    pub file_loaded: bool,
    pub load_gen: u64,
    pub eof_seq: u64,
    pub error_seq: u64,
    pub last_error: Option<String>,
    pub last_error_is_decode: bool,
}

#[derive(Debug, Clone)]
pub struct LoadMediaRequest {
    pub url: String,
    pub audio_url: Option<String>,
    pub subtitle_url: Option<String>,
    pub start_secs: Option<f64>,
    pub paused: bool,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub is_live: bool,
    pub audio_only: bool,
    pub caption_font_size: u32,
    pub caption_bg_opacity: u32,
    pub load_gen: u64,
}

enum MpvCmd {
    LoadMedia(LoadMediaRequest),
    SetPaused(bool),
    SeekAbsolute(f64),
    FrameStep(bool),
    SetVolume(f64),
    SetMute(bool),
    SetSpeed(f64),
    SetSubtitle {
        url: Option<String>,
        font_size_pct: u32,
        bg_opacity_pct: u32,
    },
    SetCaptionStyle {
        font_size_pct: u32,
        bg_opacity_pct: u32,
    },
    SetAudioOnly(bool),
    SetHwdec(bool),
    Stop,
}

pub struct MpvEngine {
    lib: Arc<MpvLib>,
    handle: SendMpvHandle,
    cmd_tx: Option<mpsc::Sender<MpvCmd>>,
    snapshot: Arc<Mutex<Arc<MpvSnapshot>>>,
    snap_gen: Arc<AtomicU64>,
    time_repaint_mode: Arc<AtomicU8>,
    shutdown_flag: Arc<AtomicBool>,
    cmd_thread: Option<JoinHandle<()>>,
    event_thread: Option<JoinHandle<()>>,
}

impl MpvEngine {
    pub fn new(hardware_acceleration: bool, egui_ctx: egui::Context) -> Result<Self, String> {
        let (lib, lib_path) = MpvLib::load()?;
        let raw_handle = unsafe { (lib.mpv_create)() };
        if raw_handle.is_null() {
            return Err("mpv_create returned null".to_owned());
        }

        let hwdec = hwdec_mode(hardware_acceleration);

        let options = [
            ("vo", "libmpv"),
            ("vid", "auto"),
            ("audio", "auto"),
            ("keep-open", "no"),
            ("gpu-api", "opengl"),
            #[cfg(target_os = "windows")]
            ("gpu-hwdec-interop", "no"),
            ("gpu-dumb-mode", "no"),
            ("scale", "spline36"),
            ("cscale", "bilinear"),
            ("dscale", "mitchell"),
            ("deband", "no"),
            ("correct-downscaling", "yes"),
            ("linear-downscaling", "yes"),
            ("dither-depth", "auto"),
            ("sigmoid-upscaling", "no"),
            ("icc-profile-auto", "no"),
            ("gpu-shader-cache", "no"),
            ("hls-bitrate", "max"),
            ("hwdec", hwdec),
            ("hwdec-codecs", if hardware_acceleration { "all" } else { "none" }),
            ("vd-lavc-threads", "4"),
            ("cache", "yes"),
            ("demuxer-max-bytes", "16MiB"),
            ("demuxer-max-back-bytes", "2MiB"),
            ("demuxer-readahead-secs", "8"),
            ("demuxer-donate-buffer", "no"),
            ("cache-secs", "8"),
            ("audio-buffer", "0.2"),
            ("demuxer-lavf-o", "allowed_extensions=ALL"),
            ("ytdl", "no"),
            ("sub-auto", "no"),
            ("osc", "no"),
            ("osd-bar", "no"),
            ("osd-level", "0"),
            ("audio-pitch-correction", "yes"),
            ("network-timeout", "20"),
            ("tls-verify", "no"),
            ("video-timing-offset", "0"),
            ("idle", "yes"),
            ("input-default-bindings", "no"),
            ("input-vo-keyboard", "no"),
        ];

        for (name, val) in options {
            if let Err(err) = lib.set_option_string(raw_handle, name, val) {
                if name == "vo" {
                    unsafe { (lib.mpv_terminate_destroy)(raw_handle) };
                    return Err(format!(
                        "Failed to configure mpv option {name}={val}: {err}"
                    ));
                }
                tracing::warn!("mpv option {name}={val} ignored: {err}");
            }
        }

        if let Err(err) = lib.request_log_messages(raw_handle, "warn") {
            tracing::warn!("mpv_request_log_messages failed: {err}");
        }

        let init_rc = unsafe { (lib.mpv_initialize)(raw_handle) };
        if init_rc < 0 {
            let msg = lib.error_string(init_rc);
            unsafe { (lib.mpv_terminate_destroy)(raw_handle) };
            return Err(format!("mpv_initialize failed: {msg} ({init_rc})"));
        }

        let observed: [(u64, &str, c_int); 16] = [
            (PROP_TIME_POS, "time-pos", MPV_FORMAT_DOUBLE),
            (PROP_DURATION, "duration", MPV_FORMAT_DOUBLE),
            (PROP_PAUSE, "pause", MPV_FORMAT_FLAG),
            (PROP_PAUSED_FOR_CACHE, "paused-for-cache", MPV_FORMAT_FLAG),
            (PROP_CORE_IDLE, "core-idle", MPV_FORMAT_FLAG),
            (
                PROP_CACHE_DURATION,
                "demuxer-cache-duration",
                MPV_FORMAT_DOUBLE,
            ),
            (PROP_VOLUME, "volume", MPV_FORMAT_DOUBLE),
            (PROP_MUTE, "mute", MPV_FORMAT_FLAG),
            (PROP_SPEED, "speed", MPV_FORMAT_DOUBLE),
            (PROP_VIDEO_W, "video-out-params/dw", MPV_FORMAT_INT64),
            (PROP_VIDEO_H, "video-out-params/dh", MPV_FORMAT_INT64),
            (PROP_VIDEO_CODEC, "video-codec", MPV_FORMAT_STRING),
            (PROP_AUDIO_CODEC, "audio-codec-name", MPV_FORMAT_STRING),
            (PROP_SUB_TEXT, "sub-text", MPV_FORMAT_STRING),
            (PROP_EOF_REACHED, "eof-reached", MPV_FORMAT_FLAG),
            (PROP_SEEKING, "seeking", MPV_FORMAT_FLAG),
        ];

        for (id, name, format) in observed {
            if let Err(err) = lib.observe_property(raw_handle, id, name, format) {
                tracing::warn!("mpv_observe_property({name}) failed: {err}");
            }
        }

        let snapshot = Arc::new(Mutex::new(Arc::new(MpvSnapshot {
            volume: 100.0,
            speed: 1.0,
            core_idle: true,
            ..MpvSnapshot::default()
        })));
        let snap_gen = Arc::new(AtomicU64::new(1));
        let time_repaint_mode = Arc::new(AtomicU8::new(TIME_REPAINT_4HZ));
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let send_handle = SendMpvHandle(raw_handle);

        let (cmd_tx, cmd_rx) = mpsc::channel::<MpvCmd>();

        let cmd_thread = {
            let cmd_lib = Arc::clone(&lib);
            let cmd_snapshot = Arc::clone(&snapshot);
            let cmd_snap_gen = Arc::clone(&snap_gen);
            let cmd_shutdown = Arc::clone(&shutdown_flag);
            let cmd_egui_ctx = egui_ctx.clone();
            match std::thread::Builder::new()
                .name("mpv-cmd".to_owned())
                .spawn(move || {
                    run_cmd_loop(
                        cmd_lib,
                        send_handle,
                        cmd_rx,
                        cmd_snapshot,
                        cmd_snap_gen,
                        cmd_shutdown,
                        cmd_egui_ctx,
                    );
                }) {
                Ok(handle) => handle,
                Err(e) => {
                    unsafe { (lib.mpv_terminate_destroy)(raw_handle) };
                    return Err(format!("Failed to spawn mpv-cmd thread: {e}"));
                }
            }
        };

        let event_thread = {
            let ev_lib = Arc::clone(&lib);
            let ev_snapshot = Arc::clone(&snapshot);
            let ev_snap_gen = Arc::clone(&snap_gen);
            let ev_time_repaint_mode = Arc::clone(&time_repaint_mode);
            let ev_shutdown = Arc::clone(&shutdown_flag);
            match std::thread::Builder::new()
                .name("mpv-events".to_owned())
                .spawn(move || {
                    run_event_loop(
                        ev_lib,
                        send_handle,
                        ev_snapshot,
                        ev_snap_gen,
                        ev_time_repaint_mode,
                        ev_shutdown,
                        egui_ctx,
                    );
                }) {
                Ok(handle) => handle,
                Err(e) => {
                    shutdown_flag.store(true, Ordering::Release);
                    drop(cmd_tx);
                    let _ = cmd_thread.join();
                    unsafe { (lib.mpv_terminate_destroy)(raw_handle) };
                    return Err(format!("Failed to spawn mpv-events thread: {e}"));
                }
            }
        };

        tracing::info!(path = %lib_path.display(), "initialized libmpv engine");
        Ok(Self {
            lib,
            handle: send_handle,
            cmd_tx: Some(cmd_tx),
            snapshot,
            snap_gen,
            time_repaint_mode,
            shutdown_flag,
            cmd_thread: Some(cmd_thread),
            event_thread: Some(event_thread),
        })
    }

    pub fn snapshot_gen(&self) -> u64 {
        self.snap_gen.load(Ordering::Acquire)
    }

    pub fn snapshot_arc(&self) -> Arc<MpvSnapshot> {
        Arc::clone(&self.snapshot.lock())
    }

    pub fn set_time_repaint_mode(&self, mode: u8) {
        self.time_repaint_mode.store(mode, Ordering::Release);
    }

    pub fn load_media(&self, req: LoadMediaRequest) {
        self.send_cmd(MpvCmd::LoadMedia(req));
    }

    pub fn set_paused(&self, paused: bool) {
        update_snapshot(&self.snapshot, &self.snap_gen, |s| s.paused = paused);
        self.send_cmd(MpvCmd::SetPaused(paused));
    }

    pub fn seek_absolute(&self, secs: f64) {
        if secs.is_finite() {
            self.send_cmd(MpvCmd::SeekAbsolute(secs.max(0.0)));
        }
    }

    pub fn frame_step(&self, forward: bool) {
        self.send_cmd(MpvCmd::FrameStep(forward));
    }

    pub fn set_volume(&self, volume: f64) {
        if volume.is_finite() {
            let clamped = volume.clamp(0.0, 150.0);
            update_snapshot(&self.snapshot, &self.snap_gen, |s| s.volume = clamped);
            self.send_cmd(MpvCmd::SetVolume(clamped));
        }
    }

    pub fn set_mute(&self, muted: bool) {
        update_snapshot(&self.snapshot, &self.snap_gen, |s| s.muted = muted);
        self.send_cmd(MpvCmd::SetMute(muted));
    }

    pub fn set_speed(&self, speed: f64) {
        if speed.is_finite() {
            let clamped = speed.clamp(0.25, 4.0);
            update_snapshot(&self.snapshot, &self.snap_gen, |s| s.speed = clamped);
            self.send_cmd(MpvCmd::SetSpeed(clamped));
        }
    }

    pub fn set_subtitle(&self, url: Option<String>, font_size_pct: u32, bg_opacity_pct: u32) {
        self.send_cmd(MpvCmd::SetSubtitle {
            url,
            font_size_pct,
            bg_opacity_pct,
        });
    }

    pub fn set_caption_style(&self, font_size_pct: u32, bg_opacity_pct: u32) {
        self.send_cmd(MpvCmd::SetCaptionStyle {
            font_size_pct,
            bg_opacity_pct,
        });
    }

    pub fn set_audio_only(&self, audio_only: bool) {
        self.send_cmd(MpvCmd::SetAudioOnly(audio_only));
    }

    pub fn set_hwdec(&self, enabled: bool) {
        self.send_cmd(MpvCmd::SetHwdec(enabled));
    }

    pub fn stop(&self) {
        self.send_cmd(MpvCmd::Stop);
    }

    pub(crate) fn raw_handle(&self) -> *mut MpvHandle {
        self.handle.0
    }

    pub(crate) fn lib(&self) -> &Arc<MpvLib> {
        &self.lib
    }

    pub fn shutdown(&mut self) {
        if self.handle.0.is_null() {
            return;
        }

        self.shutdown_flag.store(true, Ordering::Release);
        drop(self.cmd_tx.take());

        if let Some(handle) = self.cmd_thread.take() {
            let _ = handle.join();
        }

        unsafe {
            (self.lib.mpv_wakeup)(self.handle.0);
        }

        if let Some(handle) = self.event_thread.take() {
            let _ = handle.join();
        }

        let raw = self.handle.0;
        self.handle.0 = std::ptr::null_mut();
        unsafe {
            (self.lib.mpv_terminate_destroy)(raw);
        }
    }

    fn send_cmd(&self, cmd: MpvCmd) {
        if let Some(tx) = self.cmd_tx.as_ref() {
            let _ = tx.send(cmd);
        }
    }
}

impl Drop for MpvEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn update_snapshot(
    snapshot: &Mutex<Arc<MpvSnapshot>>,
    snap_gen: &AtomicU64,
    f: impl FnOnce(&mut MpvSnapshot),
) {
    let mut guard = snapshot.lock();
    f(Arc::make_mut(&mut *guard));
    snap_gen.fetch_add(1, Ordering::Release);
}

fn run_cmd_loop(
    lib: Arc<MpvLib>,
    handle: SendMpvHandle,
    rx: mpsc::Receiver<MpvCmd>,
    snapshot: Arc<Mutex<Arc<MpvSnapshot>>>,
    snap_gen: Arc<AtomicU64>,
    shutdown_flag: Arc<AtomicBool>,
    egui_ctx: egui::Context,
) {
    while let Ok(cmd) = rx.recv() {
        if shutdown_flag.load(Ordering::Acquire) {
            break;
        }
        execute_cmd(&lib, handle.0, cmd, &snapshot, &snap_gen, &egui_ctx);
    }
}

fn execute_cmd(
    lib: &MpvLib,
    handle: *mut MpvHandle,
    cmd: MpvCmd,
    snapshot: &Mutex<Arc<MpvSnapshot>>,
    snap_gen: &AtomicU64,
    egui_ctx: &egui::Context,
) {
    match cmd {
        MpvCmd::LoadMedia(req) => {
            execute_load_media(lib, handle, req, snapshot, snap_gen, egui_ctx)
        }
        MpvCmd::SetPaused(paused) => {
            if let Err(err) = lib.set_property_flag(handle, "pause", paused) {
                tracing::warn!("mpv set pause failed: {err}");
            }
        }
        MpvCmd::SeekAbsolute(secs) => {
            let target = format!("{secs:.3}");
            if let Err(err) = lib.command(handle, &["seek", &target, "absolute"]) {
                tracing::warn!("mpv seek absolute failed: {err}");
            }
        }
        MpvCmd::FrameStep(forward) => {
            let op = if forward {
                "frame-step"
            } else {
                "frame-back-step"
            };
            if let Err(err) = lib.command(handle, &[op]) {
                tracing::warn!("mpv {op} failed: {err}");
            }
        }
        MpvCmd::SetVolume(volume) => {
            if let Err(err) = lib.set_property_double(handle, "volume", volume) {
                tracing::warn!("mpv set volume failed: {err}");
            }
        }
        MpvCmd::SetMute(muted) => {
            if let Err(err) = lib.set_property_flag(handle, "mute", muted) {
                tracing::warn!("mpv set mute failed: {err}");
            }
        }
        MpvCmd::SetSpeed(speed) => {
            if let Err(err) = lib.set_property_double(handle, "speed", speed) {
                tracing::warn!("mpv set speed failed: {err}");
            }
        }
        MpvCmd::SetSubtitle {
            url,
            font_size_pct,
            bg_opacity_pct,
        } => {
            apply_caption_style(lib, handle, font_size_pct, bg_opacity_pct);
            let _ = lib.command(handle, &["change-list", "sub-files", "clr", ""]);
            let _ = lib.command(handle, &["sub-remove"]);
            match url {
                Some(sub_url) if !sub_url.is_empty() => {
                    if let Err(err) = lib.command(handle, &["sub-add", &sub_url, "select"]) {
                        tracing::warn!("mpv sub-add failed: {err}");
                    }
                }
                _ => {
                    let _ = lib.set_property_string(handle, "sid", "no");
                    update_snapshot(snapshot, snap_gen, |s| s.subtitle_text.clear());
                    egui_ctx.request_repaint();
                }
            }
        }
        MpvCmd::SetCaptionStyle {
            font_size_pct,
            bg_opacity_pct,
        } => {
            apply_caption_style(lib, handle, font_size_pct, bg_opacity_pct);
        }
        MpvCmd::SetAudioOnly(audio_only) => {
            let val = if audio_only { "no" } else { "auto" };
            if let Err(err) = lib.set_property_string(handle, "vid", val) {
                tracing::warn!("mpv set vid={val} failed: {err}");
            }
        }
        MpvCmd::SetHwdec(enabled) => {
            let val = hwdec_mode(enabled);
            let codecs = if enabled { "all" } else { "none" };
            let _ = lib.set_property_string(handle, "hwdec-codecs", codecs);
            if let Err(err) = lib.set_property_string(handle, "hwdec", val) {
                tracing::warn!("mpv set hwdec={val} failed: {err}");
            }
        }
        MpvCmd::Stop => {
            let _ = lib.command(handle, &["stop"]);
            let _ = lib.command(handle, &["change-list", "audio-files", "clr", ""]);
            let _ = lib.command(handle, &["change-list", "sub-files", "clr", ""]);
            update_snapshot(snapshot, snap_gen, |snap| {
                snap.buffering = false;
                snap.seeking = false;
                snap.file_loaded = false;
                snap.eof_reached = false;
                snap.video_w = 0;
                snap.video_h = 0;
                snap.subtitle_text.clear();
            });
            egui_ctx.request_repaint();
        }
    }
}

fn hwdec_mode(enabled: bool) -> &'static str {
    if !enabled {
        return "no";
    }
    #[cfg(target_os = "windows")]
    {
        "d3d11va-copy"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "auto-safe"
    }
}

fn execute_load_media(
    lib: &MpvLib,
    handle: *mut MpvHandle,
    req: LoadMediaRequest,
    snapshot: &Mutex<Arc<MpvSnapshot>>,
    snap_gen: &AtomicU64,
    egui_ctx: &egui::Context,
) {
    let eff_speed = if req.is_live {
        1.0
    } else {
        req.speed.clamp(0.25, 4.0)
    };
    let eff_volume = req.volume.clamp(0.0, 150.0);
    let start_pos = match req.start_secs {
        Some(secs) if secs.is_finite() && secs > 0.0 && !req.is_live => Some(secs),
        _ => None,
    };

    update_snapshot(snapshot, snap_gen, |snap| {
        snap.load_gen = req.load_gen;
        snap.time_pos = start_pos.unwrap_or(0.0);
        snap.duration = 0.0;
        snap.paused = req.paused;
        snap.buffering = true;
        snap.volume = eff_volume;
        snap.muted = req.muted;
        snap.speed = eff_speed;
        snap.eof_reached = false;
        snap.seeking = false;
        snap.file_loaded = false;
        snap.video_w = 0;
        snap.video_h = 0;
        snap.subtitle_text.clear();
        snap.last_error = None;
        snap.last_error_is_decode = false;
    });
    egui_ctx.request_repaint();

    let _ = lib.command(handle, &["stop"]);
    let _ = lib.command(handle, &["change-list", "audio-files", "clr", ""]);
    let _ = lib.command(handle, &["change-list", "sub-files", "clr", ""]);

    let start_val = match start_pos {
        Some(secs) => format!("+{secs:.2}"),
        None => "none".to_owned(),
    };
    if let Err(err) = lib.set_property_string(handle, "start", &start_val) {
        tracing::warn!("mpv set start={start_val} failed: {err}");
    }

    let _ = lib.set_property_string(handle, "pause", if req.paused { "yes" } else { "no" });
    let _ = lib.set_property_string(handle, "vid", if req.audio_only { "no" } else { "auto" });

    if let Some(audio_url) = req.audio_url.as_deref()
        && !audio_url.is_empty()
        && let Err(err) = lib.command(handle, &["change-list", "audio-files", "append", audio_url])
    {
        tracing::warn!("mpv append audio-files failed: {err}");
    }

    apply_caption_style(lib, handle, req.caption_font_size, req.caption_bg_opacity);
    if let Some(sub_url) = req.subtitle_url.as_deref()
        && !sub_url.is_empty()
    {
        if let Err(err) = lib.command(handle, &["change-list", "sub-files", "append", sub_url]) {
            tracing::warn!("mpv append sub-files failed: {err}");
        }
        let _ = lib.set_property_string(handle, "sid", "auto");
    } else {
        let _ = lib.set_property_string(handle, "sid", "no");
    }

    let _ = lib.set_property_double(handle, "speed", eff_speed);
    let _ = lib.set_property_double(handle, "volume", eff_volume);
    let _ = lib.set_property_flag(handle, "mute", req.muted);

    if let Err(err) = lib.command(handle, &["loadfile", &req.url, "replace"]) {
        tracing::error!("mpv loadfile failed: {err}");
        update_snapshot(snapshot, snap_gen, |snap| {
            snap.buffering = false;
            snap.file_loaded = false;
            snap.error_seq = snap.error_seq.wrapping_add(1);
            snap.last_error = Some(err);
            snap.last_error_is_decode = false;
        });
        egui_ctx.request_repaint();
    }
}

fn apply_caption_style(
    lib: &MpvLib,
    handle: *mut MpvHandle,
    font_size_pct: u32,
    bg_opacity_pct: u32,
) {
    let scale = (font_size_pct.clamp(50, 250) as f64) / 100.0;
    let _ = lib.set_property_double(handle, "sub-scale", scale);

    let alpha = (bg_opacity_pct.min(100) as f64) / 100.0;
    let bg_color = format!("0.0/0.0/0.0/{alpha:.3}");
    let _ = lib.set_property_string(handle, "sub-back-color", &bg_color);
}

fn record_mid_play_http_error(
    count: &mut u32,
    window_start: &mut Option<Instant>,
    now: Instant,
) -> bool {
    const WINDOW: Duration = Duration::from_secs(12);
    const THRESHOLD: u32 = 3;
    match *window_start {
        Some(start) if now.saturating_duration_since(start) <= WINDOW => {
            *count = count.saturating_add(1);
        }
        _ => {
            *window_start = Some(now);
            *count = 1;
        }
    }
    *count >= THRESHOLD
}

fn run_event_loop(
    lib: Arc<MpvLib>,
    handle: SendMpvHandle,
    snapshot: Arc<Mutex<Arc<MpvSnapshot>>>,
    snap_gen: Arc<AtomicU64>,
    time_repaint_mode: Arc<AtomicU8>,
    shutdown_flag: Arc<AtomicBool>,
    egui_ctx: egui::Context,
) {
    let mut last_decode_err_at: Option<Instant> = None;
    let mut last_time_repaint_bucket: (u8, i64) = (0, -1);
    let mut file_loading = false;
    let mut pre_load_http_err_count: u32 = 0;
    let mut pre_load_aborted = false;
    let mut mid_play_http_err_count: u32 = 0;
    let mut mid_play_http_err_window: Option<Instant> = None;
    let mut mid_play_aborted = false;
    let mut last_progress_reset_pos: f64 = 0.0;

    while !shutdown_flag.load(Ordering::Acquire) {
        let ev_ptr = unsafe { (lib.mpv_wait_event)(handle.0, 0.25) };
        if ev_ptr.is_null() {
            continue;
        }

        let ev = unsafe { *ev_ptr };
        match ev.event_id {
            MPV_EVENT_NONE => continue,
            MPV_EVENT_SHUTDOWN => break,
            MPV_EVENT_LOG_MESSAGE => {
                if !ev.data.is_null() {
                    let msg = unsafe { &*ev.data.cast::<MpvEventLogMessage>() };
                    let prefix = cstr_lossy(msg.prefix);
                    let text = cstr_lossy(msg.text);
                    let trimmed = text.trim_end();
                    if !trimmed.is_empty() {
                        if msg.log_level <= MPV_LOG_LEVEL_ERROR {
                            tracing::error!(target: "libmpv", "[{prefix}] {trimmed}");
                            if looks_like_decode_error(&prefix, trimmed) {
                                last_decode_err_at = Some(Instant::now());
                            }
                        } else if msg.log_level <= MPV_LOG_LEVEL_WARN {
                            tracing::warn!(target: "libmpv", "[{prefix}] {trimmed}");
                        }

                        // Abort quickly when FFmpeg's HLS demuxer hits HTTP 403/410 on initial
                        // segments, or when an active HLS session gets revoked mid-playback
                        // (~30 min YouTube token cutoff), so the player can seamlessly refresh.
                        let is_fatal_http = trimmed.contains("HTTP error 403")
                            || trimmed.contains("HTTP error 410")
                            || trimmed.contains("HTTP error 404");
                        if is_fatal_http {
                            let loaded = snapshot.lock().file_loaded;
                            if !loaded && file_loading && !pre_load_aborted {
                                pre_load_http_err_count = pre_load_http_err_count.saturating_add(1);
                                if pre_load_http_err_count >= 2 {
                                    pre_load_aborted = true;
                                    file_loading = false;
                                    tracing::warn!(
                                        "aborting stream load after {pre_load_http_err_count} initial HTTP errors ({trimmed})"
                                    );
                                    let _ = lib.command(handle.0, &["stop"]);
                                    update_snapshot(&snapshot, &snap_gen, |snap| {
                                        snap.buffering = false;
                                        snap.seeking = false;
                                        snap.file_loaded = false;
                                        snap.error_seq = snap.error_seq.wrapping_add(1);
                                        snap.last_error = Some(trimmed.to_owned());
                                        snap.last_error_is_decode = false;
                                    });
                                    egui_ctx.request_repaint();
                                }
                            } else if loaded
                                && !mid_play_aborted
                                && (trimmed.contains("HTTP error 403")
                                    || trimmed.contains("HTTP error 410"))
                                && record_mid_play_http_error(
                                    &mut mid_play_http_err_count,
                                    &mut mid_play_http_err_window,
                                    Instant::now(),
                                )
                            {
                                mid_play_aborted = true;
                                tracing::warn!(
                                    "refreshing active stream after {mid_play_http_err_count} mid-playback HTTP errors ({trimmed})"
                                );
                                let _ = lib.command(handle.0, &["stop"]);
                                update_snapshot(&snapshot, &snap_gen, |snap| {
                                    snap.buffering = true;
                                    snap.seeking = false;
                                    snap.error_seq = snap.error_seq.wrapping_add(1);
                                    snap.last_error = Some(trimmed.to_owned());
                                    snap.last_error_is_decode = false;
                                });
                                egui_ctx.request_repaint();
                            }
                        }
                    }
                }
            }
            MPV_EVENT_START_FILE => {
                file_loading = true;
                pre_load_http_err_count = 0;
                pre_load_aborted = false;
                mid_play_http_err_count = 0;
                mid_play_http_err_window = None;
                mid_play_aborted = false;
                last_progress_reset_pos = 0.0;
                update_snapshot(&snapshot, &snap_gen, |snap| {
                    snap.file_loaded = false;
                    snap.eof_reached = false;
                    snap.buffering = true;
                });
                egui_ctx.request_repaint();
            }
            MPV_EVENT_FILE_LOADED => {
                file_loading = false;
                pre_load_http_err_count = 0;
                pre_load_aborted = false;
                mid_play_http_err_count = 0;
                mid_play_http_err_window = None;
                mid_play_aborted = false;
                update_snapshot(&snapshot, &snap_gen, |snap| {
                    snap.file_loaded = true;
                    snap.eof_reached = false;
                    snap.last_error = None;
                    snap.last_error_is_decode = false;
                });
                egui_ctx.request_repaint();
            }
            MPV_EVENT_VIDEO_RECONFIG => {
                egui_ctx.request_repaint();
            }
            MPV_EVENT_SEEK => {
                update_snapshot(&snapshot, &snap_gen, |snap| snap.seeking = true);
                egui_ctx.request_repaint();
            }
            MPV_EVENT_PLAYBACK_RESTART => {
                mid_play_http_err_count = 0;
                mid_play_http_err_window = None;
                update_snapshot(&snapshot, &snap_gen, |snap| {
                    snap.seeking = false;
                    snap.buffering = false;
                });
                egui_ctx.request_repaint();
            }
            MPV_EVENT_END_FILE => {
                file_loading = false;
                if !ev.data.is_null() {
                    let end = unsafe { &*ev.data.cast::<MpvEventEndFile>() };
                    match end.reason {
                        MPV_END_FILE_REASON_EOF => {
                            update_snapshot(&snapshot, &snap_gen, |snap| {
                                snap.eof_reached = true;
                                snap.buffering = false;
                                snap.seeking = false;
                                snap.eof_seq = snap.eof_seq.wrapping_add(1);
                            });
                            egui_ctx.request_repaint();
                        }
                        MPV_END_FILE_REASON_ERROR => {
                            let err_str = lib.error_string(end.error);
                            let recent_decode = last_decode_err_at
                                .is_some_and(|t| t.elapsed() < Duration::from_secs(5));
                            let is_decode = recent_decode
                                || matches!(
                                    end.error,
                                    MPV_ERROR_UNKNOWN_FORMAT
                                        | MPV_ERROR_VO_INIT_FAILED
                                        | MPV_ERROR_UNSUPPORTED
                                );
                            update_snapshot(&snapshot, &snap_gen, |snap| {
                                snap.buffering = false;
                                snap.seeking = false;
                                snap.file_loaded = false;
                                snap.error_seq = snap.error_seq.wrapping_add(1);
                                snap.last_error = Some(err_str);
                                snap.last_error_is_decode = is_decode;
                            });
                            egui_ctx.request_repaint();
                        }
                        MPV_END_FILE_REASON_STOP | MPV_END_FILE_REASON_QUIT => {
                            update_snapshot(&snapshot, &snap_gen, |snap| {
                                snap.buffering = false;
                                snap.seeking = false;
                                snap.file_loaded = false;
                            });
                            egui_ctx.request_repaint();
                        }
                        _ => {}
                    }
                }
            }
            MPV_EVENT_PROPERTY_CHANGE if !ev.data.is_null() => {
                let prop = unsafe { &*ev.data.cast::<MpvEventProperty>() };
                if ev.reply_userdata == PROP_TIME_POS
                    && prop.format == MPV_FORMAT_DOUBLE
                    && !prop.data.is_null()
                {
                    let val = unsafe { *prop.data.cast::<f64>() };
                    if val.is_finite() && (val - last_progress_reset_pos).abs() >= 2.0 {
                        last_progress_reset_pos = val;
                        mid_play_http_err_count = 0;
                        mid_play_http_err_window = None;
                    }
                }
                let should_repaint = handle_property_change(
                    ev.reply_userdata,
                    prop,
                    &snapshot,
                    &snap_gen,
                    &time_repaint_mode,
                    &mut last_time_repaint_bucket,
                );
                if should_repaint {
                    egui_ctx.request_repaint();
                }
            }
            _ => {}
        }
    }
}

fn handle_property_change(
    prop_id: u64,
    prop: &MpvEventProperty,
    snapshot: &Mutex<Arc<MpvSnapshot>>,
    snap_gen: &AtomicU64,
    time_repaint_mode: &AtomicU8,
    last_time_repaint_bucket: &mut (u8, i64),
) -> bool {
    let mut guard = snapshot.lock();
    match prop_id {
        PROP_TIME_POS => {
            if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() {
                let val = unsafe { *prop.data.cast::<f64>() };
                if val.is_finite() {
                    let next_pos = val.max(0.0);
                    let prev = guard.time_pos;
                    let clear_buffering =
                        guard.file_loaded && !guard.paused && (next_pos - prev).abs() > 0.02;
                    let cleared_buffering = clear_buffering && guard.buffering;
                    if (next_pos - prev).abs() > 1e-4 || cleared_buffering {
                        let snap = Arc::make_mut(&mut *guard);
                        snap.time_pos = next_pos;
                        if clear_buffering {
                            snap.buffering = false;
                        }
                        snap_gen.fetch_add(1, Ordering::Release);
                    }
                    if cleared_buffering {
                        return true;
                    }
                    let mode = time_repaint_mode.load(Ordering::Acquire);
                    let bucket = match mode {
                        TIME_REPAINT_4HZ => (next_pos * 4.0) as i64,
                        TIME_REPAINT_1HZ => next_pos as i64,
                        _ => return false,
                    };
                    if (mode, bucket) != *last_time_repaint_bucket {
                        *last_time_repaint_bucket = (mode, bucket);
                        return true;
                    }
                }
            }
            false
        }
        PROP_DURATION => {
            if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() {
                let val = unsafe { *prop.data.cast::<f64>() };
                if val.is_finite() {
                    let clamped = val.max(0.0);
                    if (guard.duration - clamped).abs() > 0.01 {
                        Arc::make_mut(&mut *guard).duration = clamped;
                        snap_gen.fetch_add(1, Ordering::Release);
                        return true;
                    }
                }
            } else if prop.format == MPV_FORMAT_NONE && guard.duration != 0.0 {
                Arc::make_mut(&mut *guard).duration = 0.0;
                snap_gen.fetch_add(1, Ordering::Release);
                return true;
            }
            false
        }
        PROP_PAUSE => read_flag(prop).is_some_and(|v| {
            update_snap_eq(&mut guard, snap_gen, |s| &s.paused, |s| &mut s.paused, v)
        }),
        PROP_PAUSED_FOR_CACHE => read_flag(prop).is_some_and(|v| {
            update_snap_eq(&mut guard, snap_gen, |s| &s.buffering, |s| &mut s.buffering, v)
        }),
        PROP_CORE_IDLE => read_flag(prop).is_some_and(|v| {
            update_snap_eq(&mut guard, snap_gen, |s| &s.core_idle, |s| &mut s.core_idle, v)
        }),
        PROP_CACHE_DURATION => {
            if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() {
                let val = unsafe { *prop.data.cast::<f64>() };
                if val.is_finite() {
                    let clamped = val.max(0.0);
                    if (guard.cache_duration - clamped).abs() > 0.25 {
                        Arc::make_mut(&mut *guard).cache_duration = clamped;
                        snap_gen.fetch_add(1, Ordering::Release);
                        return time_repaint_mode.load(Ordering::Acquire) >= TIME_REPAINT_4HZ;
                    }
                }
            } else if prop.format == MPV_FORMAT_NONE && guard.cache_duration != 0.0 {
                Arc::make_mut(&mut *guard).cache_duration = 0.0;
                snap_gen.fetch_add(1, Ordering::Release);
            }
            false
        }
        PROP_VOLUME => {
            if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() {
                let val = unsafe { *prop.data.cast::<f64>() };
                if val.is_finite() && (guard.volume - val).abs() > 0.05 {
                    Arc::make_mut(&mut *guard).volume = val;
                    snap_gen.fetch_add(1, Ordering::Release);
                    return true;
                }
            }
            false
        }
        PROP_MUTE => read_flag(prop).is_some_and(|v| {
            update_snap_eq(&mut guard, snap_gen, |s| &s.muted, |s| &mut s.muted, v)
        }),
        PROP_SPEED => {
            if prop.format == MPV_FORMAT_DOUBLE && !prop.data.is_null() {
                let val = unsafe { *prop.data.cast::<f64>() };
                if val.is_finite() && (guard.speed - val).abs() > 0.005 {
                    Arc::make_mut(&mut *guard).speed = val;
                    snap_gen.fetch_add(1, Ordering::Release);
                    return true;
                }
            }
            false
        }
        PROP_VIDEO_W => {
            let val = read_i64(prop).unwrap_or(0).max(0);
            update_snap_eq(&mut guard, snap_gen, |s| &s.video_w, |s| &mut s.video_w, val)
        }
        PROP_VIDEO_H => {
            let val = read_i64(prop).unwrap_or(0).max(0);
            update_snap_eq(&mut guard, snap_gen, |s| &s.video_h, |s| &mut s.video_h, val)
        }
        PROP_VIDEO_CODEC => {
            let val = read_string(prop).unwrap_or_default();
            update_snap_eq(
                &mut guard,
                snap_gen,
                |s| &s.video_codec,
                |s| &mut s.video_codec,
                val,
            )
        }
        PROP_AUDIO_CODEC => {
            let val = read_string(prop).unwrap_or_default();
            update_snap_eq(
                &mut guard,
                snap_gen,
                |s| &s.audio_codec,
                |s| &mut s.audio_codec,
                val,
            )
        }
        PROP_SUB_TEXT => {
            let val = read_string(prop).unwrap_or_default();
            update_snap_eq(
                &mut guard,
                snap_gen,
                |s| &s.subtitle_text,
                |s| &mut s.subtitle_text,
                val,
            )
        }
        PROP_EOF_REACHED => read_flag(prop).is_some_and(|v| {
            update_snap_eq(&mut guard, snap_gen, |s| &s.eof_reached, |s| &mut s.eof_reached, v)
        }),
        PROP_SEEKING => read_flag(prop).is_some_and(|v| {
            update_snap_eq(&mut guard, snap_gen, |s| &s.seeking, |s| &mut s.seeking, v)
        }),
        _ => false,
    }
}

fn read_flag(prop: &MpvEventProperty) -> Option<bool> {
    if prop.format == MPV_FORMAT_FLAG && !prop.data.is_null() {
        let raw = unsafe { *prop.data.cast::<c_int>() };
        Some(raw != 0)
    } else {
        None
    }
}

fn read_i64(prop: &MpvEventProperty) -> Option<i64> {
    if prop.format == MPV_FORMAT_INT64 && !prop.data.is_null() {
        Some(unsafe { *prop.data.cast::<i64>() })
    } else {
        None
    }
}

fn read_string(prop: &MpvEventProperty) -> Option<String> {
    if prop.format == MPV_FORMAT_STRING && !prop.data.is_null() {
        let str_ptr = unsafe { *prop.data.cast::<*const c_char>() };
        if str_ptr.is_null() {
            return None;
        }
        Some(
            unsafe { CStr::from_ptr(str_ptr) }
                .to_string_lossy()
                .into_owned(),
        )
    } else {
        None
    }
}

fn cstr_lossy(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

fn update_snap_eq<T: PartialEq>(
    guard: &mut Arc<MpvSnapshot>,
    snap_gen: &AtomicU64,
    get: impl FnOnce(&MpvSnapshot) -> &T,
    get_mut: impl FnOnce(&mut MpvSnapshot) -> &mut T,
    value: T,
) -> bool {
    if *get(guard) != value {
        *get_mut(Arc::make_mut(guard)) = value;
        snap_gen.fetch_add(1, Ordering::Release);
        true
    } else {
        false
    }
}

fn looks_like_decode_error(prefix: &str, text: &str) -> bool {
    let p = prefix.to_ascii_lowercase();
    if matches!(p.as_str(), "vd" | "ad" | "vo" | "hwdec" | "lavc")
        || p.starts_with("ffmpeg/video")
        || p.starts_with("vo/")
    {
        return true;
    }
    let t = text.to_ascii_lowercase();
    t.contains("decoder") || t.contains("hwdec") || t.contains("codec")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mid_play_http_error_triggers_on_third_error_within_window_and_resets_after_window() {
        let t0 = Instant::now();
        let mut count = 0;
        let mut window = None;
        assert!(!record_mid_play_http_error(&mut count, &mut window, t0));
        assert!(!record_mid_play_http_error(
            &mut count,
            &mut window,
            t0 + Duration::from_secs(3)
        ));
        assert!(record_mid_play_http_error(
            &mut count,
            &mut window,
            t0 + Duration::from_secs(6)
        ));

        let mut count2 = 0;
        let mut window2 = None;
        assert!(!record_mid_play_http_error(&mut count2, &mut window2, t0));
        assert!(!record_mid_play_http_error(
            &mut count2,
            &mut window2,
            t0 + Duration::from_secs(2)
        ));
        assert!(!record_mid_play_http_error(
            &mut count2,
            &mut window2,
            t0 + Duration::from_secs(20)
        ));
        assert_eq!(count2, 1);
    }
}
