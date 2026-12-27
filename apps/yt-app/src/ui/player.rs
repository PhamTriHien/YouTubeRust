use crate::i18n::{tr, tr_str};
use crate::state::{
    ActiveMedia, AppContext, AuthState, NavState, OfflineEntryMeta, PlayerState, Route,
    set_native_fullscreen, set_pip_window, set_window_title,
};
use crate::ui::icons::{
    IconAudioOnly, IconCaptions, IconClose, IconFullscreen, IconFullscreenExit, IconLoop,
    IconMiniPlayer, IconNext, IconPause, IconPipWindow, IconPlay, IconPrev, IconSettings,
    IconStats, IconTheater, IconThumbDown, IconThumbUp, IconVolumeHigh, IconVolumeMute,
};
use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use serde::Serialize;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use yt_core::innertube::default_thumb;
use yt_core::json::{format_duration, is_valid_video_id, now_unix};
use yt_core::transcript::build_timedtext_url;
use yt_core::{
    StreamInfo, VideoItem, WatchInfo, WatchtimeSession, fmt_class, hls_audio_choice, pick_formats,
};
use yt_services::{sponsor_category_color, sponsor_category_name};
use yt_store::downloads::DownloadStatus;
use yt_store::{Store, settings_to_format_prefs};

const SPEED_OPTIONS: [f64; 10] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];

const TRANSLATE_LANGS: [(&str, &str); 8] = [
    ("en", "English"),
    ("vi", "Tiếng Việt"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("zh-Hans", "中文 (简体)"),
    ("es", "Español"),
    ("fr", "Français"),
    ("de", "Deutsch"),
];

#[derive(Clone, PartialEq)]
struct CaptionEntry {
    name: String,
    lang: String,
    auto: bool,
    base_url: String,
    is_translatable: bool,
    proxy_url: String,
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

fn toggle_captions(
    caps: &[CaptionEntry],
    pref_lang: &str,
    ui_lang: &str,
    content_lang: &str,
    mut selected_caption: Signal<Option<usize>>,
    mut last_caption: Signal<Option<usize>>,
) -> Option<usize> {
    let cur_cap = *selected_caption.peek();
    if let Some(cur) = cur_cap {
        last_caption.set(Some(cur));
        selected_caption.set(None);
        None
    } else if !caps.is_empty() {
        let target = (*last_caption.peek())
            .filter(|&i| i < caps.len())
            .or_else(|| pick_preferred_caption(caps, pref_lang, ui_lang, content_lang));
        if let Some(idx) = target {
            last_caption.set(Some(idx));
        }
        selected_caption.set(target);
        target
    } else {
        None
    }
}

fn cancel_upnext(
    mut upnext_seq: Signal<u64>,
    mut upnext_countdown: Signal<Option<(u64, VideoItem, u8)>>,
) {
    let next_seq = *upnext_seq.peek() + 1;
    upnext_seq.set(next_seq);
    upnext_countdown.set(None);
}

fn active_is_live(a: &ActiveMedia) -> bool {
    a.video.is_live
        || a.stream.as_ref().is_some_and(|s| s.is_live)
        || a.watch.as_ref().is_some_and(|w| w.is_live)
}

fn active_sb_categories(st: &yt_store::Settings) -> Vec<String> {
    let mut cats: Vec<String> = st
        .sb_actions
        .iter()
        .filter(|(_, act)| act.as_str() != "off")
        .map(|(cat, _)| cat.clone())
        .collect();
    cats.sort();
    cats
}

fn toggle_mute(
    ctx: &AppContext,
    mut nav: NavState,
    mut player: PlayerState,
    mut volume: Signal<f64>,
    mut sb_muted_active: Signal<bool>,
) -> bool {
    if *sb_muted_active.peek() {
        sb_muted_active.set(false);
        player.muted.set(false);
        if *volume.peek() <= 1.0 {
            volume.set(50.0);
            player.volume.set(0.5);
            if let Ok(s) = ctx.store.update_settings(|s| s.volume = 50.0) {
                nav.settings.set((*s).clone());
            }
        }
        let _ = document::eval("window.__ytOverrideSbMute && window.__ytOverrideSbMute();");
        return false;
    }
    let currently_muted = *player.muted.peek() || *volume.peek() <= 1.0;
    let next_m = !currently_muted;
    if !next_m && *volume.peek() <= 1.0 {
        volume.set(50.0);
        player.volume.set(0.5);
        if let Ok(s) = ctx.store.update_settings(|s| s.volume = 50.0) {
            nav.settings.set((*s).clone());
        }
    }
    player.muted.set(next_m);
    next_m
}

fn toggle_fullscreen(ctx: &AppContext, mut player: PlayerState) {
    let next_fs = !*player.is_fullscreen.peek();
    if next_fs && *player.pip_window.peek() {
        player.pip_window.set(false);
        let st = ctx.store.settings_snapshot();
        set_pip_window(false, Some((st.window_width, st.window_height)));
    }
    player.is_fullscreen.set(next_fs);
    set_native_fullscreen(next_fs);
}

fn advance_upnext(
    mut player: PlayerState,
    mut nav: NavState,
    mut upnext_seq: Signal<u64>,
    mut upnext_countdown: Signal<Option<(u64, VideoItem, u8)>>,
) {
    let next_seq = *upnext_seq.peek() + 1;
    upnext_seq.set(next_seq);
    upnext_countdown.set(None);
    let was_mini = *player.force_mini.peek();
    let (auto_next, hide_shorts) = {
        let s = nav.settings.peek();
        (s.autoplay_next, s.hide_shorts)
    };
    if let Some(next) = player.advance_next(auto_next, hide_shorts)
        && matches!(nav.current(), Route::Watch { .. })
    {
        if was_mini {
            player.force_mini.set(true);
            player.keep_mini_once.set(true);
        }
        let next_pl = player
            .active
            .peek()
            .as_ref()
            .and_then(|a| a.playlist_id.clone());
        nav.navigate(Route::Watch {
            video_id: next.id,
            playlist_id: next_pl,
            start_secs: None,
        });
    }
}

fn format_stream_source(src: yt_core::StreamSource) -> &'static str {
    match src {
        yt_core::StreamSource::VisionOs => "VisionOS",
        yt_core::StreamSource::Ios => "iOS",
        yt_core::StreamSource::IosProducer => "iOS Producer",
        yt_core::StreamSource::AndroidVr => "Android VR",
        yt_core::StreamSource::Android => "Android",
        yt_core::StreamSource::TvHtml5 => "TV HTML5",
        yt_core::StreamSource::WebSafari => "Web (Safari)",
        yt_core::StreamSource::Mweb => "Mobile Web",
        yt_core::StreamSource::WebAuthed => "Web (Signed in)",
    }
}

#[derive(Serialize)]
struct JsSbSegment<'a> {
    uuid: &'a str,
    category: &'a str,
    category_name: &'a str,
    action: &'a str,
    start: f64,
    end: f64,
}

#[derive(Clone, PartialEq)]
struct OfflineTarget {
    url: String,
    is_hls: bool,
    resume_secs: f64,
}

enum WatchtimeEvent {
    Progress { secs: f64, dur: f64, playing: bool },
    Finish { secs: f64 },
    Abort,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlayerMode {
    Hidden,
    DockedWatch,
    DockedShorts,
    Mini,
}

fn show_osd(
    mut osd_seq: Signal<u64>,
    mut osd_text: Signal<Option<(u64, String)>>,
    text: impl Into<String>,
) {
    let seq = *osd_seq.peek() + 1;
    osd_seq.set(seq);
    osd_text.set(Some((seq, text.into())));
    spawn(async move {
        tokio::time::sleep(Duration::from_millis(900)).await;
        if osd_text.peek().as_ref().is_some_and(|(s, _)| *s == seq) {
            osd_text.set(None);
        }
    });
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

fn is_terminal_unavailable_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("this video is unavailable")
        || lower.contains("private video")
        || lower.contains("video removed")
        || lower.contains("members-only")
}

fn is_auth_required_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("sign in")
        || lower.contains("login")
        || lower.contains("age")
        || lower.contains("members-only")
        || lower.contains("private")
}

fn is_media_decode_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("media_err_decode")
        || lower.contains("media_err_src_not_supported")
        || lower.contains("pipeline_error_decode")
        || lower.contains("bufferappenderror")
        || lower.contains("bufferaddcodecerror")
        || lower.contains("fragparsingerror")
        || lower.contains("decode")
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

fn is_hevc_only_codec(codecs: &str) -> bool {
    let c = codecs.to_ascii_lowercase();
    c.contains("hvc1") || c.contains("hev1") || c.contains("dvh1") || c.contains("dvhe")
}

fn compute_quality_options(stream: &StreamInfo) -> Vec<u32> {
    let mut opts: Vec<u32> = if stream.hls_only {
        let non_hevc: Vec<u32> = stream
            .video
            .iter()
            .filter(|f| !is_hevc_only_codec(&f.codecs))
            .map(fmt_class)
            .filter(|h| *h > 0)
            .collect();
        if non_hevc.is_empty() {
            stream
                .video
                .iter()
                .map(fmt_class)
                .filter(|h| *h > 0)
                .collect()
        } else {
            non_hevc
        }
    } else {
        stream
            .video
            .iter()
            .map(fmt_class)
            .filter(|h| *h > 0)
            .collect()
    };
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

fn build_heatmap_path(heatmap: &[(f64, f64, f32)], total_dur: f64) -> Option<String> {
    if heatmap.is_empty() {
        return None;
    }
    let inferred_end = heatmap
        .iter()
        .map(|(s, d, _)| (*s + *d).max(0.0))
        .fold(0.0_f64, f64::max);
    let total = if total_dur > 0.0 {
        total_dur
    } else {
        inferred_end
    };
    if total <= 0.0 {
        return None;
    }
    let max_val = heatmap
        .iter()
        .map(|(_, _, v)| v.max(0.0))
        .fold(0.0_f32, f32::max);
    if max_val <= 0.0 {
        return None;
    }

    let pts: Vec<(f64, f64)> = heatmap
        .iter()
        .map(|(start, dur, val)| {
            let x = (((start + dur * 0.5) / total).clamp(0.0, 1.0)) * 1000.0;
            let norm = (val.max(0.0) / max_val).clamp(0.0, 1.0) as f64;
            let y = 32.0 - norm * 30.0;
            (x, y)
        })
        .collect();

    let mut path = String::from("M 0 32");
    if let Some(&(x0, y0)) = pts.first() {
        let _ = write!(path, " L {x0:.1} {y0:.1}");
    }
    for win in pts.windows(2) {
        let (x0, y0) = win[0];
        let (x1, y1) = win[1];
        let mx = (x0 + x1) * 0.5;
        let my = (y0 + y1) * 0.5;
        let _ = write!(path, " Q {x0:.1} {y0:.1} {mx:.1} {my:.1}");
    }
    if let Some(&(xl, yl)) = pts.last() {
        let _ = write!(path, " L {xl:.1} {yl:.1}");
    }
    path.push_str(" L 1000 32 Z");
    Some(path)
}

fn active_chapter_title(watch: Option<&WatchInfo>, secs: f64) -> Option<&str> {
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

fn filter_active_sb<'a>(
    segments: &'a [yt_services::SponsorSegment],
    st: &yt_store::Settings,
) -> Vec<JsSbSegment<'a>> {
    if !st.sponsorblock {
        return Vec::new();
    }
    segments
        .iter()
        .filter_map(|s| {
            if s.action == "poi" || s.action == "full" || s.end <= s.start + 0.15 {
                return None;
            }
            let act = st
                .sb_actions
                .get(&s.category)
                .map(String::as_str)
                .unwrap_or("show");
            let action = match act {
                "skip" => {
                    if s.action == "mute" {
                        "mute"
                    } else {
                        "skip"
                    }
                }
                "mute" => "mute",
                _ => return None,
            };
            Some(JsSbSegment {
                uuid: &s.uuid,
                category: &s.category,
                category_name: sponsor_category_name(&s.category),
                action,
                start: s.start,
                end: s.end,
            })
        })
        .collect()
}

struct OnlinePlaybackTarget {
    video_url: String,
    audio_url: Option<String>,
    is_hls: bool,
    mode_label: &'static str,
    resolution_label: String,
    codecs_label: String,
}

fn format_fmt_res(f: &yt_core::StreamFormat) -> String {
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
    st: &yt_store::Settings,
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
                is_hls: false,
                mode_label: "Audio Only",
                resolution_label: "Audio Only".into(),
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
                        pin_single: q > 0,
                        allow_hevc: false,
                        strict_codec: codec_override.is_some(),
                    },
                ),
                audio_url: None,
                is_hls: true,
                mode_label: "Audio Only (HLS)",
                resolution_label: "Audio Only".into(),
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
                    pin_single: q > 0,
                    allow_hevc: false,
                    strict_codec: codec_override.is_some(),
                },
            ),
            audio_url: None,
            is_hls: true,
            mode_label: "HLS",
            resolution_label: if q > 0 {
                format!("{q}p")
            } else {
                "Auto".into()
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
            is_hls: false,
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
            is_hls: false,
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
            is_hls: false,
            mode_label: if a_usable.is_some() { "DASH" } else { "Video Only" },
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
        is_hls: false,
        mode_label: "Audio Only",
        resolution_label: "Audio Only".into(),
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
            WatchtimeEvent::Abort => {
                session = None;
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

fn sync_docking(selector: Option<&str>) {
    let sel_json = match selector {
        Some(s) => serde_json::to_string(s).unwrap_or_else(|_| "null".into()),
        None => "null".into(),
    };
    let script = format!(
        r#"(function() {{
            const selector = {sel_json};
            if (window.__ytDockCleanup) {{
                try {{ window.__ytDockCleanup(); }} catch (_) {{}}
                window.__ytDockCleanup = null;
            }}
            if (window.__ytHostFlipAnim) {{
                try {{ window.__ytHostFlipAnim.cancel(); }} catch (_) {{}}
                window.__ytHostFlipAnim = null;
            }}
            window.__ytShortsDragging = false;
            if (window.__ytShortsSnapAnim) {{
                try {{ window.__ytShortsSnapAnim.cancel(); }} catch (_) {{}}
                window.__ytShortsSnapAnim = null;
            }}
            const host = document.getElementById('yt-player-host');
            if (!host) return;
            const prefersReduced = !!(window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches);

            if (!selector) {{
                const prev = window.__ytLastHostRect;
                host.style.left = '';
                host.style.top = '';
                host.style.right = '';
                host.style.bottom = '';
                host.style.width = '';
                host.style.height = '';
                host.style.transform = '';
                host.style.display = '';
                host.style.clipPath = 'none';
                if (host.classList.contains('mode-mini')) {{
                    const next = host.getBoundingClientRect();
                    window.__ytLastHostRect = {{ left: next.left, top: next.top, width: next.width, height: next.height, mode: 'mini' }};
                    if (prev && prev.mode === 'docked' && prev.width > 0 && prev.height > 0 && next.width > 0 && next.height > 0 && !prefersReduced && typeof host.animate === 'function') {{
                        const dx = prev.left - next.left;
                        const dy = prev.top - next.top;
                        const sx = prev.width / next.width;
                        const sy = prev.height / next.height;
                        if (Math.abs(dx) > 2 || Math.abs(dy) > 2 || Math.abs(sx - 1) > 0.02 || Math.abs(sy - 1) > 0.02) {{
                            const anim = host.animate(
                                [
                                    {{ transformOrigin: 'top left', transform: 'translate3d(' + dx + 'px, ' + dy + 'px, 0) scale(' + sx + ', ' + sy + ')' }},
                                    {{ transformOrigin: 'top left', transform: 'translate3d(0px, 0px, 0) scale(1, 1)' }},
                                ],
                                {{ duration: 210, easing: 'cubic-bezier(0.32, 0.72, 0, 1)' }}
                            );
                            window.__ytHostFlipAnim = anim;
                            anim.onfinish = () => {{
                                if (window.__ytHostFlipAnim === anim) window.__ytHostFlipAnim = null;
                            }};
                        }}
                    }}
                }} else {{
                    window.__ytLastHostRect = null;
                }}
                return;
            }}

            let rafId = 0;
            let scheduled = false;
            let metricsDirty = true;
            let ro = null;
            let mo = null;
            let classMo = null;
            let scrollEl = null;
            let appShell = null;
            let ms = null;
            let tb = null;
            let sb = null;
            let isFsOrPip = false;
            let visTop = 0;
            let visLeft = 0;
            let observedSlot = null;
            let observedStage = null;

            const updateChromeMetrics = () => {{
                appShell = document.querySelector('.app-shell');
                ms = document.getElementById('yt-main-scroll') || document.querySelector('.main-scroll');
                tb = document.querySelector('.top-bar');
                sb = document.querySelector('.sidebar');
                isFsOrPip = !!(appShell && (appShell.classList.contains('native-fullscreen') || appShell.classList.contains('pip-window')));
                let nextTop = ms ? ms.getBoundingClientRect().top : 0;
                if (tb) {{
                    const tbr = tb.getBoundingClientRect();
                    if (tbr.height > 0) nextTop = Math.max(nextTop, tbr.bottom);
                }}
                let nextLeft = ms ? ms.getBoundingClientRect().left : 0;
                if (sb) {{
                    const sbr = sb.getBoundingClientRect();
                    if (sbr.width > 0 && sbr.height > 0 && getComputedStyle(sb).display !== 'none') {{
                        nextLeft = Math.max(nextLeft, sbr.right);
                    }}
                }}
                visTop = nextTop;
                visLeft = nextLeft;
            }};

            let didFlipCheck = false;
            const syncSlot = () => {{
                if (!host.classList.contains('mode-docked')) return false;
                if (document.fullscreenElement === host) {{
                    if (host.style.clipPath !== 'none') host.style.clipPath = 'none';
                    if (host.style.transform !== '') host.style.transform = '';
                    if (host.style.left !== '') host.style.left = '';
                    if (host.style.top !== '') host.style.top = '';
                    if (host.style.width !== '') host.style.width = '';
                    if (host.style.height !== '') host.style.height = '';
                    return true;
                }}
                if (window.__ytShortsDragging && selector === '#yt-shorts-player-slot') {{
                    return true;
                }}
                const slot = document.querySelector(selector);
                if (!slot) return false;
                if (ro && slot !== observedSlot) {{
                    if (observedSlot) {{
                        try {{ ro.unobserve(observedSlot); }} catch (_) {{}}
                    }}
                    ro.observe(slot);
                    observedSlot = slot;
                }}
                const r = slot.getBoundingClientRect();
                if (r.width > 0 && r.height > 0) {{
                    const prev = !didFlipCheck ? window.__ytLastHostRect : null;
                    const w = r.width + 'px';
                    const h = r.height + 'px';
                    const tf = 'translate3d(' + r.left + 'px, ' + r.top + 'px, 0)';
                    if (host.style.left !== '0px') host.style.left = '0px';
                    if (host.style.top !== '0px') host.style.top = '0px';
                    if (host.style.width !== w) host.style.width = w;
                    if (host.style.height !== h) host.style.height = h;
                    if (host.style.transform !== tf) host.style.transform = tf;
                    if (host.style.display !== 'flex') host.style.display = 'flex';
                    window.__ytDockPos = {{ x: r.left, y: r.top }};
                    window.__ytLastHostRect = {{ left: r.left, top: r.top, width: r.width, height: r.height, mode: 'docked' }};
                    if (!didFlipCheck) {{
                        didFlipCheck = true;
                        if (prev && prev.mode === 'mini' && prev.width > 0 && prev.height > 0 && !prefersReduced && typeof host.animate === 'function') {{
                            const sx = prev.width / r.width;
                            const sy = prev.height / r.height;
                            if (Math.abs(prev.left - r.left) > 2 || Math.abs(prev.top - r.top) > 2 || Math.abs(sx - 1) > 0.02 || Math.abs(sy - 1) > 0.02) {{
                                const anim = host.animate(
                                    [
                                        {{ transformOrigin: 'top left', transform: 'translate3d(' + prev.left + 'px, ' + prev.top + 'px, 0) scale(' + sx + ', ' + sy + ')' }},
                                        {{ transformOrigin: 'top left', transform: 'translate3d(' + r.left + 'px, ' + r.top + 'px, 0) scale(1, 1)' }},
                                    ],
                                    {{ duration: 210, easing: 'cubic-bezier(0.32, 0.72, 0, 1)' }}
                                );
                                window.__ytHostFlipAnim = anim;
                                anim.onfinish = () => {{
                                    if (window.__ytHostFlipAnim === anim) window.__ytHostFlipAnim = null;
                                }};
                            }}
                        }}
                    }}

                    if (isFsOrPip || selector === '#yt-shorts-player-slot') {{
                        if (host.style.clipPath !== 'none') host.style.clipPath = 'none';
                    }} else if (r.top < visTop || r.left < visLeft) {{
                        const clipTop = Math.max(0, visTop - r.top);
                        const clipLeft = Math.max(0, visLeft - r.left);
                        const nextClip = 'inset(' + clipTop + 'px 0px 0px ' + clipLeft + 'px)';
                        if (host.style.clipPath !== nextClip) host.style.clipPath = nextClip;
                    }} else if (host.style.clipPath !== 'none') {{
                        host.style.clipPath = 'none';
                    }}
                }}
                return true;
            }};

            const scheduleSync = (dirtyMetrics) => {{
                if (dirtyMetrics) metricsDirty = true;
                if (scheduled) return;
                scheduled = true;
                rafId = requestAnimationFrame(() => {{
                    scheduled = false;
                    if (metricsDirty) {{
                        metricsDirty = false;
                        updateChromeMetrics();
                    }}
                    syncSlot();
                }});
            }};
            const onScroll = () => {{
                if (window.__ytHostFlipAnim) {{
                    try {{ window.__ytHostFlipAnim.cancel(); }} catch (_) {{}}
                    window.__ytHostFlipAnim = null;
                }}
                scheduleSync(false);
            }};
            const onResizeOrChrome = () => scheduleSync(true);
            const onFsChange = () => {{
                updateChromeMetrics();
                metricsDirty = false;
                if (document.fullscreenElement !== host) {{
                    syncSlot();
                }} else {{
                    if (host.style.clipPath !== 'none') host.style.clipPath = 'none';
                    if (host.style.transform !== '') host.style.transform = '';
                    if (host.style.left !== '') host.style.left = '';
                    if (host.style.top !== '') host.style.top = '';
                    if (host.style.width !== '') host.style.width = '';
                    if (host.style.height !== '') host.style.height = '';
                }}
            }};

            updateChromeMetrics();
            metricsDirty = false;
            scrollEl = ms;
            if (typeof ResizeObserver !== 'undefined') {{
                ro = new ResizeObserver(onResizeOrChrome);
                if (scrollEl) ro.observe(scrollEl);
                if (tb) ro.observe(tb);
                if (sb) ro.observe(sb);
                if (appShell) ro.observe(appShell);
            }}
            if (typeof MutationObserver !== 'undefined') {{
                if (scrollEl) {{
                    mo = new MutationObserver(() => {{
                        const stage = document.querySelector('.shorts-stage');
                        if (stage && stage !== observedStage) {{
                            observedStage = stage;
                            mo.observe(stage, {{ childList: true }});
                        }}
                        scheduleSync(true);
                    }});
                    mo.observe(scrollEl, {{ childList: true }});
                    const stage = document.querySelector('.shorts-stage');
                    if (stage) {{
                        observedStage = stage;
                        mo.observe(stage, {{ childList: true }});
                    }}
                }}
                if (appShell) {{
                    classMo = new MutationObserver(onResizeOrChrome);
                    classMo.observe(appShell, {{ attributes: true, attributeFilter: ['class'] }});
                }}
            }}
            if (scrollEl) scrollEl.addEventListener('scroll', onScroll, {{ passive: true }});
            window.addEventListener('resize', onResizeOrChrome);
            document.addEventListener('fullscreenchange', onFsChange);

            let attempts = 0;
            const tryMount = () => {{
                const ok = syncSlot();
                attempts += 1;
                if (!ok && attempts < 15) {{
                    rafId = requestAnimationFrame(tryMount);
                }}
            }};
            tryMount();

            window.__ytDockCleanup = () => {{
                if (rafId) cancelAnimationFrame(rafId);
                if (ro) ro.disconnect();
                if (mo) mo.disconnect();
                if (classMo) classMo.disconnect();
                if (scrollEl) scrollEl.removeEventListener('scroll', onScroll);
                window.removeEventListener('resize', onResizeOrChrome);
                document.removeEventListener('fullscreenchange', onFsChange);
            }};
        }})();"#
    );
    let _ = document::eval(&script);
}

#[allow(clippy::too_many_arguments)]
fn build_playback_script(
    seq: u64,
    vid_json: &str,
    src_json: &str,
    audio_src_json: &str,
    is_hls: bool,
    is_live: bool,
    is_track_switch: bool,
    hls_url_json: &str,
    sb_json: &str,
    resume_secs: f64,
    speed: f64,
    vol: f64,
    is_muted: bool,
    cap_js: i64,
) -> String {
    format!(
        r#"const seq = {seq};
        const videoId = {vid_json};
        const srcUrl = {src_json};
        const audioSrcUrl = {audio_src_json};
        const isHls = {is_hls};
        const isLive = {is_live};
        const isTrackSwitch = {is_track_switch};
        const hlsScriptUrl = {hls_url_json};
        const sbSegments = {sb_json};
        const initialResume = {resume_secs};
        const initialSpeed = {speed};
        const effectiveSpeed = isLive ? 1.0 : initialSpeed;
        const initialVol = {vol};
        const initialMuted = {is_muted};
        const initialCap = {cap_js};

        const video = document.getElementById('yt-video');
        if (!video) return;

        const sameVideo = video.dataset.videoId === videoId;
        const prevSwitchTime = (window.__ytTrackSwitchTime
            && window.__ytTrackSwitchTime.videoId === videoId
            && isFinite(window.__ytTrackSwitchTime.time)
            && window.__ytTrackSwitchTime.time > 0)
            ? window.__ytTrackSwitchTime.time
            : 0;
        const curVideoTime = (isFinite(video.currentTime) && video.currentTime > 0) ? video.currentTime : 0;
        const preservedTime = curVideoTime > 0 ? curVideoTime : prevSwitchTime;
        let resumeAt = initialResume;
        if (sameVideo) {{
            if (isLive) {{
                if (isTrackSwitch && preservedTime > 0 && isFinite(video.duration) && video.duration > 0 && (video.duration - preservedTime) > 15) {{
                    resumeAt = preservedTime;
                }} else if (!(initialResume > 0)) {{
                    resumeAt = 0;
                }}
            }} else if (preservedTime > 0) {{
                resumeAt = preservedTime;
            }}
        }}
        if (isTrackSwitch && sameVideo && resumeAt > 0) {{
            window.__ytTrackSwitchTime = {{ videoId, time: resumeAt }};
        }} else if (!sameVideo || !isTrackSwitch) {{
            window.__ytTrackSwitchTime = null;
        }}
        let wasPaused = false;
        const hasAttachedMedia = Boolean(video.currentSrc || video.src || video.srcObject);
        if (isTrackSwitch && sameVideo) {{
            const autoBgPaused = !!window.__ytAndroidBg
                && video.dataset.ytFocusPaused !== '1'
                && video.dataset.ytUserPaused !== '1';
            wasPaused = (video.dataset.ytUserPaused === '1')
                || (!autoBgPaused && hasAttachedMedia && video.readyState >= 1 && video.paused);
            if (wasPaused && video.dataset.ytFocusPaused !== '1') {{
                video.dataset.ytUserPaused = '1';
            }}
        }}
        if (!sameVideo) {{
            delete video.dataset.ytUserPaused;
            delete video.dataset.ytFocusPaused;
            window.__ytSkippedIds = new Set();
            window.__ytUnmutedSbIds = new Set();
            window.__ytActiveSbMuteIds = [];
        }} else {{
            if (!window.__ytSkippedIds) window.__ytSkippedIds = new Set();
            if (!window.__ytUnmutedSbIds) window.__ytUnmutedSbIds = new Set();
            if (!Array.isArray(window.__ytActiveSbMuteIds)) window.__ytActiveSbMuteIds = [];
        }}
        video.dataset.videoId = videoId;
        window.__ytIsLive = isLive;

        if (window.__ytCleanup) {{
            try {{ window.__ytCleanup(); }} catch (_) {{}}
        }}

        const oldAudio = document.getElementById('yt-audio');
        if (oldAudio) {{
            try {{ oldAudio.pause(); }} catch (_) {{}}
            oldAudio.removeAttribute('src');
            oldAudio.load();
            oldAudio.remove();
        }}
        window.__ytAudio = null;

        window.__ytDuckGain = typeof window.__ytDuckGain === 'number' ? window.__ytDuckGain : 1.0;
        window.__ytUserVol = Math.max(0, Math.min(1, initialVol));

        let audioEl = null;
        if (audioSrcUrl) {{
            audioEl = document.createElement('audio');
            audioEl.id = 'yt-audio';
            audioEl.preload = 'metadata';
            audioEl.crossOrigin = 'anonymous';
            audioEl.style.display = 'none';
            audioEl.src = audioSrcUrl;
            audioEl.volume = Math.max(0, Math.min(1, window.__ytUserVol * window.__ytDuckGain));
            audioEl.muted = !!initialMuted;
            audioEl.playbackRate = effectiveSpeed;
            const shell = document.getElementById('yt-player-shell');
            if (shell) shell.appendChild(audioEl);
            window.__ytAudio = audioEl;
        }}

        window.__ytSbSegments = Array.isArray(sbSegments) ? sbSegments : [];
        window.__ytMutedBySb = false;
        window.__ytUserMuted = !!initialMuted;
        window.__ytWantCaption = initialCap;
        window.__ytIsBuffering = false;

        let lastStateAt = 0;
        let lastSavedAt = 0;
        let resolveEval = null;
        const evalDone = new Promise((r) => {{ resolveEval = r; }});
        const playRetryTimers = [];
        let cleanedUp = false;
        let netRetryTimer = 0;
        let netRetries = 0;
        let mediaRecoverStage = 0;
        let stableSince = 0;
        let suppressVolSync = false;
        let stallTimer = 0;
        let stallBaseTime = 0;
        let stallSoftReloaded = false;
        let softReloadPending = false;
        let stallReloadMetaHandler = null;
        let audioReloadMetaHandler = null;
        let pausedAudioForVideoBuf = false;
        let pausedVideoForAudioBuf = false;
        let audioRetried = false;

        const clearPlayRetryTimers = () => {{
            while (playRetryTimers.length > 0) {{
                clearTimeout(playRetryTimers.pop());
            }}
        }};

        const safePlay = (el, retriesLeft) => {{
            if (!el) return;
            const left = typeof retriesLeft === 'number' ? retriesLeft : 3;
            const p = el.play();
            if (p && typeof p.catch === 'function') {{
                p.catch(() => {{
                    if (left > 0 && video.dataset.ytUserPaused !== '1' && video.dataset.ytFocusPaused !== '1' && !video.ended) {{
                        const delay = [250, 750, 1500][3 - left] || 1000;
                        const tid = setTimeout(() => safePlay(el, left - 1), delay);
                        playRetryTimers.push(tid);
                    }}
                }});
            }}
        }};

        const applyEffectiveVol = () => {{
            const eff = Math.max(0, Math.min(1, (window.__ytUserVol ?? 1.0) * (window.__ytDuckGain ?? 1.0)));
            suppressVolSync = true;
            try {{
                video.volume = eff;
                if (audioEl) audioEl.volume = eff;
            }} finally {{
                suppressVolSync = false;
            }}
        }};

        const clearStallWatchdog = () => {{
            if (stallTimer) {{
                clearTimeout(stallTimer);
                stallTimer = 0;
            }}
        }};

        const armStallWatchdog = (allowPaused) => {{
            if (cleanedUp || isHls || (!allowPaused && video.paused) || video.ended || window.__ytStageSwipeActive || window.__ytBarScrubbing) return;
            if (stallTimer) return;
            stallBaseTime = isFinite(video.currentTime) ? video.currentTime : 0;
            stallTimer = setTimeout(() => {{
                stallTimer = 0;
                if (cleanedUp || isHls || (!softReloadPending && video.paused) || video.ended) return;
                const curT = isFinite(video.currentTime) ? video.currentTime : 0;
                if (Math.abs(curT - stallBaseTime) >= 0.25) return;
                if (!stallSoftReloaded) {{
                    stallSoftReloaded = true;
                    softReloadPending = true;
                    const targetT = curT;
                    const curRate = isLive ? 1.0 : ((isFinite(video.playbackRate) && video.playbackRate > 0) ? video.playbackRate : effectiveSpeed);
                    if (stallReloadMetaHandler) {{
                        video.removeEventListener('loadedmetadata', stallReloadMetaHandler);
                        stallReloadMetaHandler = null;
                    }}
                    const onReloadMeta = () => {{
                        stallReloadMetaHandler = null;
                        softReloadPending = false;
                        clearStallWatchdog();
                        if (cleanedUp) return;
                        if (isFinite(targetT) && targetT > 0) {{
                            try {{ video.currentTime = targetT; }} catch (_) {{}}
                            syncAudioTime(targetT);
                        }}
                        video.playbackRate = curRate;
                        if (video.dataset.ytUserPaused !== '1' && video.dataset.ytFocusPaused !== '1' && !video.ended) {{
                            safePlay(video, 3);
                            if (audioEl) safePlay(audioEl, 3);
                        }}
                        armStallWatchdog(false);
                    }};
                    stallReloadMetaHandler = onReloadMeta;
                    video.addEventListener('loadedmetadata', onReloadMeta, {{ once: true }});
                    try {{
                        video.load();
                    }} catch (_) {{
                        softReloadPending = false;
                        if (stallReloadMetaHandler) {{
                            video.removeEventListener('loadedmetadata', stallReloadMetaHandler);
                            stallReloadMetaHandler = null;
                        }}
                        setBuffering(false);
                        dioxus.send({{ seq, type: 'error', message: 'Stream stalled', stalled: true }});
                        return;
                    }}
                    armStallWatchdog(true);
                }} else {{
                    softReloadPending = false;
                    if (stallReloadMetaHandler) {{
                        video.removeEventListener('loadedmetadata', stallReloadMetaHandler);
                        stallReloadMetaHandler = null;
                    }}
                    setBuffering(false);
                    dioxus.send({{ seq, type: 'error', message: 'Stream stalled', stalled: true }});
                }}
            }}, 10000);
        }};

        const markPlayingProgress = () => {{
            if (!video.paused && !video.ended) {{
                const now = Date.now();
                if (!stableSince) {{
                    stableSince = now;
                }} else if (now - stableSince >= 20000) {{
                    netRetries = 0;
                    mediaRecoverStage = 0;
                    stallSoftReloaded = false;
                    audioRetried = false;
                    stableSince = now;
                }}
            }} else {{
                stableSince = 0;
            }}
        }};

        window.__ytSafePlay = safePlay;
        window.__ytApplyVol = applyEffectiveVol;

        const setBuffering = (active) => {{
            const next = !!active;
            if (window.__ytIsBuffering !== next) {{
                window.__ytIsBuffering = next;
                dioxus.send({{ seq, type: 'buffering', active: next }});
            }}
        }};

        const syncAudioTime = (t) => {{
            if (!audioEl || !isFinite(t)) return;
            if (Math.abs((audioEl.currentTime || 0) - t) > 0.08) {{
                try {{ audioEl.currentTime = t; }} catch (_) {{}}
            }}
        }};

        const applyTracks = (idx) => {{
            window.__ytWantCaption = idx;
            if (!video.textTracks) return;
            for (let i = 0; i < video.textTracks.length; i++) {{
                video.textTracks[i].mode = (i === idx) ? 'showing' : 'disabled';
            }}
        }};

        const computeBuffered = (t) => {{
            if (!video.buffered || video.buffered.length === 0) return 0;
            let bestEnd = 0;
            for (let i = 0; i < video.buffered.length; i++) {{
                const s = video.buffered.start(i);
                const e = video.buffered.end(i);
                if (t >= s - 0.5 && t <= e + 0.5) {{
                    bestEnd = Math.max(bestEnd, e);
                }} else if (e > t && bestEnd === 0) {{
                    bestEnd = e;
                }}
            }}
            if (bestEnd === 0) {{
                bestEnd = video.buffered.end(video.buffered.length - 1);
            }}
            return isFinite(bestEnd) ? bestEnd : 0;
        }};

        const sendState = (force, allowSave) => {{
            const now = Date.now();
            let minGap = 500;
            if (window.__ytAndroidBg) {{
                minGap = 4000;
            }} else {{
                const hostEl = document.getElementById('yt-player-host');
                const shellEl = document.getElementById('yt-player-shell');
                const controlsVisible = !!(window.__ytCtrlVisible || (shellEl && shellEl.classList.contains('controls-visible')));
                const isMini = !!(hostEl && hostEl.classList.contains('mode-mini'));
                const isScrubbing = !!(window.__ytScrubbing || window.__ytBarScrubbing || window.__ytStageSwipeActive);
                const statsOpen = !!document.getElementById('yt-stats-overlay');
                if (controlsVisible || isMini || isScrubbing || statsOpen || video.paused) {{
                    minGap = 250;
                }}
            }}
            if (!force && now - lastStateAt < minGap) return;
            lastStateAt = now;
            const t = isFinite(video.currentTime) ? video.currentTime : 0;
            const d = (isFinite(video.duration) && video.duration > 0) ? video.duration : 0;
            const buf = computeBuffered(t);
            const explicitSave = allowSave === 'explicit';
            const canSave = (allowSave !== false) && (t > 1.0 || explicitSave);
            const saveNow = canSave && (force || (now - lastSavedAt >= 4000));
            if (saveNow) lastSavedAt = now;
            const reportVol = typeof window.__ytUserVol === 'number' ? window.__ytUserVol : (video.volume || 0);
            dioxus.send({{
                seq,
                type: 'state',
                time: t,
                duration: d,
                buffered: buf,
                playing: !video.paused && !video.ended,
                volume: Math.round(reportVol * 100),
                muted: !!video.muted,
                sb_muted: !!window.__ytMutedBySb,
                vw: video.videoWidth || 0,
                vh: video.videoHeight || 0,
                save: saveNow,
                explicit_save: explicitSave,
            }});
        }};
        const sendStateNow = () => sendState(true, false);
        window.__ytSendStateNow = sendStateNow;

        const evaluateSbMute = (pos) => {{
            const activeSegs = window.__ytSbSegments || [];
            const unmutedIds = window.__ytUnmutedSbIds || (window.__ytUnmutedSbIds = new Set());
            const matchingMuteIds = [];
            let shouldMute = false;
            for (const seg of activeSegs) {{
                if (seg.action === 'mute' && pos >= seg.start && pos < seg.end) {{
                    if (seg.uuid) matchingMuteIds.push(seg.uuid);
                    if (!unmutedIds.has(seg.uuid)) {{
                        shouldMute = true;
                    }}
                }}
            }}
            window.__ytActiveSbMuteIds = matchingMuteIds;
            if (shouldMute && !window.__ytMutedBySb) {{
                window.__ytMutedBySb = true;
                video.muted = true;
                if (audioEl) audioEl.muted = true;
            }} else if (!shouldMute && window.__ytMutedBySb) {{
                window.__ytMutedBySb = false;
                video.muted = !!window.__ytUserMuted;
                if (audioEl) audioEl.muted = !!window.__ytUserMuted;
            }}
        }};

        const overrideSbMute = () => {{
            const unmutedIds = window.__ytUnmutedSbIds || (window.__ytUnmutedSbIds = new Set());
            const activeIds = Array.isArray(window.__ytActiveSbMuteIds) ? window.__ytActiveSbMuteIds : [];
            for (const id of activeIds) {{
                if (id) unmutedIds.add(id);
            }}
            const curT = isFinite(video.currentTime) ? video.currentTime : 0;
            for (const seg of (window.__ytSbSegments || [])) {{
                if (seg.action === 'mute' && curT >= seg.start && curT < seg.end && seg.uuid) {{
                    unmutedIds.add(seg.uuid);
                }}
            }}
            window.__ytMutedBySb = false;
            window.__ytUserMuted = false;
            video.muted = false;
            if (audioEl) audioEl.muted = false;
            sendState(true, false);
        }};
        window.__ytOverrideSbMute = overrideSbMute;

        const updateSb = (segs) => {{
            if (cleanedUp) return;
            window.__ytSbSegments = Array.isArray(segs) ? segs : [];
            evaluateSbMute(isFinite(video.currentTime) ? video.currentTime : 0);
            sendState(true, false);
        }};
        window.__ytUpdateSb = updateSb;

        const jumpToLive = () => {{
            const hls = window.__ytHls;
            let target = NaN;
            if (hls && isFinite(hls.liveSyncPosition) && hls.liveSyncPosition > 0) {{
                target = hls.liveSyncPosition;
            }} else if (video.seekable && video.seekable.length > 0) {{
                const end = video.seekable.end(video.seekable.length - 1);
                if (isFinite(end) && end > 0) {{
                    target = Math.max(0, end - 1);
                }}
            }} else if (isFinite(video.duration) && video.duration > 0) {{
                target = Math.max(0, video.duration - 1);
            }}
            if (isFinite(target) && target >= 0) {{
                try {{ video.currentTime = target; }} catch (_) {{}}
                syncAudioTime(target);
            }}
            delete video.dataset.ytUserPaused;
            delete video.dataset.ytFocusPaused;
            safePlay(video, 3);
            if (audioEl) safePlay(audioEl, 3);
            sendState(true, false);
        }};
        window.__ytJumpToLive = jumpToLive;

        const onTimeUpdate = () => {{
            const t = video.currentTime || 0;
            if (stallTimer && Math.abs(t - stallBaseTime) >= 0.25) {{
                clearStallWatchdog();
            }}
            markPlayingProgress();
            if (window.__ytIsBuffering && !video.paused && video.readyState >= 3) {{
                setBuffering(false);
            }}
            if (audioEl && !video.paused && !video.ended) {{
                pausedAudioForVideoBuf = false;
                syncAudioTime(t);
                if (audioEl.paused && audioEl.readyState >= 2) {{
                    safePlay(audioEl, 3);
                }}
            }}
            const skippedIds = window.__ytSkippedIds || (window.__ytSkippedIds = new Set());
            const activeSegs = window.__ytSbSegments || [];
            let evalTime = t;
            for (const seg of activeSegs) {{
                if (seg.action === 'skip' && !skippedIds.has(seg.uuid) && t >= seg.start && t < seg.end - 0.15) {{
                    skippedIds.add(seg.uuid);
                    const target = (isFinite(video.duration) && video.duration > 0)
                        ? Math.min(video.duration, seg.end)
                        : seg.end;
                    video.currentTime = target;
                    syncAudioTime(target);
                    evalTime = target;
                    dioxus.send({{ seq, type: 'sb_skip', uuid: seg.uuid, category: seg.category_name, from: seg.start, to: seg.end }});
                    break;
                }}
            }}
            evaluateSbMute(evalTime);
            if (!window.__ytStageSwipeActive) {{
                sendState(false, t > 1.0);
            }}
        }};

        const onPlay = () => {{
            pausedVideoForAudioBuf = false;
            pausedAudioForVideoBuf = false;
            softReloadPending = false;
            delete video.dataset.ytUserPaused;
            delete video.dataset.ytFocusPaused;
            if (audioEl) {{
                syncAudioTime(video.currentTime || 0);
                audioEl.playbackRate = video.playbackRate || 1;
                safePlay(audioEl, 3);
            }}
            window.__ytTouchControls && window.__ytTouchControls();
            sendState(true, false);
        }};
        const onPause = () => {{
            if (softReloadPending && video.dataset.ytUserPaused !== '1' && video.dataset.ytFocusPaused !== '1') {{
                return;
            }}
            if (pausedVideoForAudioBuf && video.dataset.ytUserPaused !== '1' && video.dataset.ytFocusPaused !== '1') {{
                return;
            }}
            softReloadPending = false;
            pausedVideoForAudioBuf = false;
            pausedAudioForVideoBuf = false;
            stableSince = 0;
            clearStallWatchdog();
            if (audioEl && window.__ytAndroidBg && !video.ended && video.dataset.ytUserPaused !== '1' && video.dataset.ytFocusPaused !== '1') {{
                safePlay(video, 2);
                return;
            }}
            if (!video.ended && video.dataset.ytFocusPaused !== '1' && !window.__ytAndroidBg) {{
                video.dataset.ytUserPaused = '1';
            }}
            if (audioEl) {{
                try {{ audioEl.pause(); }} catch (_) {{}}
            }}
            window.__ytTouchControls && window.__ytTouchControls();
            setBuffering(false);
            sendState(true, (video.currentTime || 0) > 1.0);
        }};
        const onSeeking = () => {{
            clearStallWatchdog();
            if (audioEl && isFinite(video.currentTime)) {{
                try {{ audioEl.currentTime = video.currentTime; }} catch (_) {{}}
            }}
            if (!window.__ytStageSwipeActive) {{
                sendState(true, 'explicit');
            }}
        }};
        const onSeeked = () => {{
            if (isFinite(video.currentTime)) {{
                evaluateSbMute(video.currentTime);
            }}
            if (audioEl && isFinite(video.currentTime)) {{
                syncAudioTime(video.currentTime);
                if (pausedVideoForAudioBuf && audioEl.readyState >= 3 && video.dataset.ytUserPaused !== '1' && video.dataset.ytFocusPaused !== '1' && !video.ended) {{
                    pausedVideoForAudioBuf = false;
                    safePlay(video, 3);
                }}
            }}
        }};
        const onRateChange = () => {{
            if ((isLive || window.__ytIsLive) && Math.abs((video.playbackRate || 1) - 1.0) > 0.001) {{
                video.playbackRate = 1.0;
                if (audioEl) audioEl.playbackRate = 1.0;
                return;
            }}
            if (audioEl && isFinite(video.playbackRate) && video.playbackRate > 0) {{
                audioEl.playbackRate = video.playbackRate;
            }}
        }};
        const onWaiting = () => {{
            if (!window.__ytStageSwipeActive) {{
                setBuffering(true);
                armStallWatchdog(false);
                if (audioEl && !audioEl.paused && !video.paused && !video.ended) {{
                    pausedAudioForVideoBuf = true;
                    try {{ audioEl.pause(); }} catch (_) {{}}
                }}
            }}
        }};
        const onStalled = () => {{
            if (!window.__ytStageSwipeActive && video.readyState < 3 && !video.paused && !video.ended) {{
                setBuffering(true);
                armStallWatchdog(false);
            }}
        }};
        const onPlaying = () => {{
            window.__ytTrackSwitchTime = null;
            softReloadPending = false;
            clearStallWatchdog();
            setBuffering(false);
            markPlayingProgress();
            if (audioEl) {{
                pausedAudioForVideoBuf = false;
                syncAudioTime(video.currentTime || 0);
                if (audioEl.paused) safePlay(audioEl, 3);
            }}
            sendState(true, (video.currentTime || 0) > 1.0);
        }};
        const onCanPlay = () => setBuffering(false);
        const onCanPlayThrough = () => setBuffering(false);
        const onLoadedMetadata = () => {{
            applyTracks(window.__ytWantCaption);
            sendState(true, false);
        }};
        const onVolumeChange = () => {{
            if (!suppressVolSync) {{
                const gain = typeof window.__ytDuckGain === 'number' ? window.__ytDuckGain : 1.0;
                if (Math.abs(gain - 1.0) < 0.001) {{
                    window.__ytUserVol = Math.max(0, Math.min(1, video.volume));
                }}
            }}
            if (window.__ytMutedBySb && !video.muted) {{
                overrideSbMute();
                return;
            }}
            if (!window.__ytMutedBySb) {{
                window.__ytUserMuted = !!video.muted;
            }}
            if (audioEl) {{
                audioEl.volume = video.volume;
                audioEl.muted = video.muted;
            }}
            if (!suppressVolSync) {{
                sendState(true, false);
            }}
        }};
        const onEnded = () => {{
            softReloadPending = false;
            pausedVideoForAudioBuf = false;
            pausedAudioForVideoBuf = false;
            clearStallWatchdog();
            stableSince = 0;
            setBuffering(false);
            if (audioEl) {{
                try {{ audioEl.pause(); }} catch (_) {{}}
            }}
            const d = (isFinite(video.duration) && video.duration > 0) ? video.duration : (video.currentTime || 0);
            const reportVol = typeof window.__ytUserVol === 'number' ? window.__ytUserVol : (video.volume || 0);
            dioxus.send({{
                seq,
                type: 'state',
                time: d,
                duration: d,
                buffered: d,
                playing: false,
                volume: Math.round(reportVol * 100),
                muted: !!video.muted,
                sb_muted: !!window.__ytMutedBySb,
                save: d > 1.0,
                explicit_save: false,
            }});
            dioxus.send({{ seq, type: 'ended' }});
        }};
        const onError = () => {{
            softReloadPending = false;
            if (stallReloadMetaHandler) {{
                video.removeEventListener('loadedmetadata', stallReloadMetaHandler);
                stallReloadMetaHandler = null;
            }}
            pausedVideoForAudioBuf = false;
            pausedAudioForVideoBuf = false;
            clearStallWatchdog();
            setBuffering(false);
            if (audioEl) {{
                try {{ audioEl.pause(); }} catch (_) {{}}
            }}
            const code = video.error ? video.error.code : 0;
            const isMediaErr = code === 3 || code === 4;
            const err = video.error ? (video.error.message || ('Playback error (' + code + ')')) : 'Playback failed';
            dioxus.send({{ seq, type: 'error', message: err, mediaError: isMediaErr }});
        }};
        const onAddTrack = () => applyTracks(window.__ytWantCaption);

        const reloadAudioAt = (t) => {{
            if (!audioEl) return;
            if (audioReloadMetaHandler) {{
                audioEl.removeEventListener('loadedmetadata', audioReloadMetaHandler);
                audioReloadMetaHandler = null;
            }}
            const onAudioMeta = () => {{
                audioReloadMetaHandler = null;
                if (cleanedUp || !audioEl) return;
                if (isFinite(t) && t > 0) {{
                    try {{ audioEl.currentTime = t; }} catch (_) {{}}
                }}
                audioEl.playbackRate = isLive ? 1.0 : ((isFinite(video.playbackRate) && video.playbackRate > 0) ? video.playbackRate : effectiveSpeed);
                if ((!video.paused || pausedVideoForAudioBuf) && !video.ended && video.dataset.ytUserPaused !== '1' && video.dataset.ytFocusPaused !== '1') {{
                    safePlay(audioEl, 3);
                }}
            }};
            audioReloadMetaHandler = onAudioMeta;
            audioEl.addEventListener('loadedmetadata', onAudioMeta, {{ once: true }});
            audioEl.load();
        }};
        const onAudioWaiting = () => {{
            if (!video.paused && !video.ended && !window.__ytStageSwipeActive) {{
                setBuffering(true);
                pausedVideoForAudioBuf = true;
                try {{ video.pause(); }} catch (_) {{}}
            }}
        }};
        const onAudioPlaying = () => {{
            if (pausedVideoForAudioBuf) {{
                pausedVideoForAudioBuf = false;
                if (video.dataset.ytUserPaused !== '1' && video.dataset.ytFocusPaused !== '1' && !video.ended) {{
                    syncAudioTime(video.currentTime || 0);
                    safePlay(video, 3);
                }} else if (audioEl) {{
                    try {{ audioEl.pause(); }} catch (_) {{}}
                }}
            }}
            if (!video.paused && video.readyState >= 3) setBuffering(false);
        }};
        const onAudioStalled = () => {{
            if (audioEl && audioEl.readyState < 3 && (!video.paused || pausedVideoForAudioBuf) && !video.ended) {{
                setBuffering(true);
                if (!audioRetried) {{
                    audioRetried = true;
                    const t = video.currentTime || 0;
                    try {{
                        reloadAudioAt(t);
                    }} catch (_) {{}}
                }}
            }}
        }};
        const onAudioError = () => {{
            if (!audioEl) return;
            if (!audioRetried) {{
                audioRetried = true;
                const t = video.currentTime || 0;
                try {{
                    reloadAudioAt(t);
                    return;
                }} catch (_) {{}}
            }}
            pausedVideoForAudioBuf = false;
            pausedAudioForVideoBuf = false;
            setBuffering(false);
            try {{ video.pause(); }} catch (_) {{}}
            const code = audioEl.error ? audioEl.error.code : 0;
            const isMediaErr = code === 3 || code === 4;
            const err = audioEl.error ? (audioEl.error.message || ('Audio playback error (' + code + ')')) : 'Audio playback failed';
            dioxus.send({{ seq, type: 'error', message: err, mediaError: isMediaErr }});
        }};
        if (audioEl) {{
            audioEl.addEventListener('waiting', onAudioWaiting);
            audioEl.addEventListener('playing', onAudioPlaying);
            audioEl.addEventListener('stalled', onAudioStalled);
            audioEl.addEventListener('error', onAudioError);
        }}

        video.addEventListener('timeupdate', onTimeUpdate);
        video.addEventListener('play', onPlay);
        video.addEventListener('pause', onPause);
        video.addEventListener('seeking', onSeeking);
        video.addEventListener('seeked', onSeeked);
        video.addEventListener('ratechange', onRateChange);
        video.addEventListener('waiting', onWaiting);
        video.addEventListener('stalled', onStalled);
        video.addEventListener('playing', onPlaying);
        video.addEventListener('canplay', onCanPlay);
        video.addEventListener('canplaythrough', onCanPlayThrough);
        video.addEventListener('loadedmetadata', onLoadedMetadata);
        video.addEventListener('volumechange', onVolumeChange);
        video.addEventListener('ended', onEnded);
        video.addEventListener('error', onError);
        if (video.textTracks) {{
            video.textTracks.addEventListener('addtrack', onAddTrack);
        }}

        window.__ytCleanup = () => {{
            cleanedUp = true;
            softReloadPending = false;
            pausedVideoForAudioBuf = false;
            pausedAudioForVideoBuf = false;
            clearStallWatchdog();
            clearPlayRetryTimers();
            if (netRetryTimer) {{
                clearTimeout(netRetryTimer);
                netRetryTimer = 0;
            }}
            if (stallReloadMetaHandler) {{
                video.removeEventListener('loadedmetadata', stallReloadMetaHandler);
                stallReloadMetaHandler = null;
            }}
            if (window.__ytSafePlay === safePlay) window.__ytSafePlay = null;
            if (window.__ytApplyVol === applyEffectiveVol) window.__ytApplyVol = null;
            if (window.__ytSendStateNow === sendStateNow) window.__ytSendStateNow = null;
            if (window.__ytJumpToLive === jumpToLive) window.__ytJumpToLive = null;
            if (window.__ytOverrideSbMute === overrideSbMute) window.__ytOverrideSbMute = null;
            if (window.__ytUpdateSb === updateSb) window.__ytUpdateSb = null;
            window.__ytActiveSbMuteIds = [];
            video.removeEventListener('timeupdate', onTimeUpdate);
            video.removeEventListener('play', onPlay);
            video.removeEventListener('pause', onPause);
            video.removeEventListener('seeking', onSeeking);
            video.removeEventListener('seeked', onSeeked);
            video.removeEventListener('ratechange', onRateChange);
            video.removeEventListener('waiting', onWaiting);
            video.removeEventListener('stalled', onStalled);
            video.removeEventListener('playing', onPlaying);
            video.removeEventListener('canplay', onCanPlay);
            video.removeEventListener('canplaythrough', onCanPlayThrough);
            video.removeEventListener('loadedmetadata', onLoadedMetadata);
            video.removeEventListener('volumechange', onVolumeChange);
            video.removeEventListener('ended', onEnded);
            video.removeEventListener('error', onError);
            if (video.textTracks) {{
                video.textTracks.removeEventListener('addtrack', onAddTrack);
            }}
            if (window.__ytMetaCleanup) {{
                try {{ window.__ytMetaCleanup(); }} catch (_) {{}}
                window.__ytMetaCleanup = null;
            }}
            if (window.__ytHls) {{
                try {{ window.__ytHls.destroy(); }} catch (_) {{}}
                window.__ytHls = null;
            }}
            if (window.__ytAudio) {{
                if (audioReloadMetaHandler) {{
                    window.__ytAudio.removeEventListener('loadedmetadata', audioReloadMetaHandler);
                    audioReloadMetaHandler = null;
                }}
                window.__ytAudio.removeEventListener('waiting', onAudioWaiting);
                window.__ytAudio.removeEventListener('playing', onAudioPlaying);
                window.__ytAudio.removeEventListener('stalled', onAudioStalled);
                window.__ytAudio.removeEventListener('error', onAudioError);
                try {{ window.__ytAudio.pause(); }} catch (_) {{}}
                window.__ytAudio.removeAttribute('src');
                window.__ytAudio.load();
                window.__ytAudio.remove();
                window.__ytAudio = null;
            }}
            if (resolveEval) {{
                resolveEval();
                resolveEval = null;
            }}
        }};

        const ensureHls = () => new Promise((resolve) => {{
            if (window.Hls) return resolve(window.Hls);
            let s = document.querySelector('script[data-yt-hls="1"]')
                || Array.from(document.scripts).find((el) => el.src === hlsScriptUrl);
            if (s && (s.dataset.ytHlsState === 'error' || (s.dataset.ytHlsState === 'loaded' && !window.Hls))) {{
                try {{ s.remove(); }} catch (_) {{}}
                s = null;
            }}
            if (!s) {{
                s = document.createElement('script');
                s.src = hlsScriptUrl;
                s.dataset.ytHls = '1';
                s.onload = () => {{ s.dataset.ytHlsState = 'loaded'; }};
                s.onerror = () => {{ s.dataset.ytHlsState = 'error'; }};
                document.head.appendChild(s);
            }}
            if (window.Hls) return resolve(window.Hls);
            let settled = false;
            let tid = 0;
            const finish = (ctor) => {{
                if (settled) return;
                settled = true;
                if (tid) {{
                    clearTimeout(tid);
                    tid = 0;
                }}
                s.removeEventListener('load', onLoad);
                s.removeEventListener('error', onErr);
                resolve(ctor || null);
            }};
            const onLoad = () => finish(window.Hls || null);
            const onErr = () => {{
                try {{ s.remove(); }} catch (_) {{}}
                finish(null);
            }};
            s.addEventListener('load', onLoad, {{ once: true }});
            s.addEventListener('error', onErr, {{ once: true }});
            tid = setTimeout(() => finish(window.Hls || null), 8000);
        }});

        try {{
            applyEffectiveVol();
            video.muted = !!initialMuted;
            if (isHls) {{
                const HlsCtor = await ensureHls();
                if (cleanedUp) return;
                if (!HlsCtor || !HlsCtor.isSupported()) {{
                    dioxus.send({{ seq, type: 'error', message: 'HLS engine unavailable', hlsUnavailable: true }});
                    return;
                }}
                const hlsConfig = {{
                    enableWorker: false,
                    startPosition: resumeAt > 0 ? resumeAt : -1,
                    backBufferLength: 12,
                    maxBufferLength: 15,
                    maxMaxBufferLength: 30,
                    maxBufferSize: 30 * 1000 * 1000,
                    abrEwmaDefaultEstimate: 5000000,
                    frontBufferFlushThreshold: 30,
                    manifestLoadingTimeOut: 12000,
                    manifestLoadingMaxRetry: 2,
                    manifestLoadingRetryDelay: 1000,
                    levelLoadingTimeOut: 12000,
                    levelLoadingMaxRetry: 3,
                    fragLoadingTimeOut: 18000,
                    fragLoadingMaxRetry: 3,
                    fragLoadingRetryDelay: 1000,
                }};
                if (isLive) {{
                    hlsConfig.liveSyncDurationCount = 3;
                    if (!(resumeAt > 0)) {{
                        hlsConfig.startPosition = -1;
                    }}
                }}
                const hls = new HlsCtor(hlsConfig);
                window.__ytHls = hls;
                let manifestParsed = false;
                let pausedResumeDone = false;
                const applyPausedResume = () => {{
                    if (pausedResumeDone || !wasPaused || resumeAt <= 0) return;
                    if (isFinite(video.duration) && video.duration > 0) {{
                        pausedResumeDone = true;
                        video.currentTime = Math.min(video.duration, resumeAt);
                    }}
                }};
                hls.on(HlsCtor.Events.LEVEL_LOADED, applyPausedResume);
                video.addEventListener('canplay', applyPausedResume);
                const prevMetaCleanup = window.__ytMetaCleanup;
                window.__ytMetaCleanup = () => {{
                    video.removeEventListener('canplay', applyPausedResume);
                    if (prevMetaCleanup) prevMetaCleanup();
                }};
                hls.on(HlsCtor.Events.MANIFEST_PARSED, () => {{
                    manifestParsed = true;
                    if (hls.levels && hls.levels.length === 1) {{
                        hls.currentLevel = 0;
                        hls.loadLevel = 0;
                    }}
                    video.playbackRate = effectiveSpeed;
                    applyTracks(window.__ytWantCaption);
                    if (wasPaused) {{
                        applyPausedResume();
                    }} else {{
                        safePlay(video, 3);
                    }}
                }});
                hls.on(HlsCtor.Events.ERROR, (_, data) => {{
                    if (!data || !data.fatal) return;
                    if (data.type === HlsCtor.ErrorTypes.NETWORK_ERROR) {{
                        const code = data.response && data.response.code;
                        if (code === 403 || code === 410 || code === 404) {{
                            dioxus.send({{ seq, type: 'error', expired: true, message: data.details || 'Stream expired' }});
                        }} else if (netRetries < 2) {{
                            const delay = [1200, 2500][netRetries++];
                            const needManifestReload = !manifestParsed
                                || data.details === 'manifestLoadError'
                                || data.details === 'manifestLoadTimeOut'
                                || !hls.levels
                                || hls.levels.length === 0;
                            if (netRetryTimer) clearTimeout(netRetryTimer);
                            netRetryTimer = setTimeout(() => {{
                                netRetryTimer = 0;
                                if (window.__ytHls === hls && !cleanedUp) {{
                                    try {{
                                        if (needManifestReload) {{
                                            hls.loadSource(srcUrl);
                                        }} else {{
                                            hls.startLoad();
                                        }}
                                    }} catch (_) {{}}
                                }}
                            }}, delay);
                        }} else {{
                            dioxus.send({{ seq, type: 'error', message: data.details || 'Playback error' }});
                        }}
                    }} else if (data.type === HlsCtor.ErrorTypes.MEDIA_ERROR) {{
                        if (mediaRecoverStage === 0) {{
                            mediaRecoverStage = 1;
                            hls.recoverMediaError();
                        }} else if (mediaRecoverStage === 1) {{
                            mediaRecoverStage = 2;
                            hls.swapAudioCodec();
                            hls.recoverMediaError();
                        }} else {{
                            dioxus.send({{ seq, type: 'error', mediaError: true, message: data.details || 'Playback error' }});
                        }}
                    }} else {{
                        dioxus.send({{ seq, type: 'error', message: data.details || 'Playback error' }});
                    }}
                }});
                hls.loadSource(srcUrl);
                hls.attachMedia(video);
                await evalDone;
                return;
            }}
            video.src = srcUrl;
            const onMeta = () => {{
                window.__ytMetaCleanup = null;
                const maxSeek = isTrackSwitch ? (video.duration - 0.1) : (video.duration - 2);
                if (resumeAt > 0 && isFinite(video.duration) && resumeAt < maxSeek) {{
                    video.currentTime = resumeAt;
                    syncAudioTime(resumeAt);
                }}
                video.playbackRate = effectiveSpeed;
                applyTracks(window.__ytWantCaption);
                if (!wasPaused) {{
                    safePlay(video, 3);
                    if (audioEl) safePlay(audioEl, 3);
                }}
            }};
            window.__ytMetaCleanup = () => {{
                video.removeEventListener('loadedmetadata', onMeta);
            }};
            video.addEventListener('loadedmetadata', onMeta, {{ once: true }});
            await evalDone;
        }} catch (e) {{
            dioxus.send({{ seq, type: 'error', message: String(e) }});
        }}"#
    )
}

fn reset_js_player() {
    let _ = document::eval(
        r#"(function() {
            window.__ytBarScrubbing = false;
            window.__ytStageSwipeActive = false;
            window.__ytScrubbing = false;
            window.__ytIsBuffering = false;
            window.__ytTrackSwitchTime = null;
            window.__ytIsLive = false;
            window.__ytMutedBySb = false;
            window.__ytActiveSbMuteIds = [];
            window.__ytUnmutedSbIds = new Set();
            window.__ytJumpToLive = null;
            window.__ytOverrideSbMute = null;
            if (window.__ytResetStageSwipe) {
                try { window.__ytResetStageSwipe(); } catch (_) {}
            }
            const sw = document.getElementById('yt-seek-wrap');
            if (sw) sw.classList.remove('scrubbing');
            if (window.__ytCleanup) {
                try { window.__ytCleanup(); } catch (_) {}
                window.__ytCleanup = null;
            }
            const a = document.getElementById('yt-audio');
            if (a) {
                try { a.pause(); } catch (_) {}
                a.removeAttribute('src');
                a.load();
                a.remove();
            }
            window.__ytAudio = null;
            const v = document.getElementById('yt-video');
            if (v) {
                try { v.pause(); } catch (_) {}
                delete v.dataset.videoId;
                delete v.dataset.ytUserPaused;
                delete v.dataset.ytFocusPaused;
                v.removeAttribute('src');
                v.load();
            }
            if (window.__ytTouchControls) window.__ytTouchControls();
        })();"#,
    );
}

#[allow(clippy::too_many_arguments)]
fn handle_shortcut_event(
    val: &serde_json::Value,
    ctx: &AppContext,
    mut nav: NavState,
    mut auth: AuthState,
    mut player: PlayerState,
    mut selected_speed: Signal<f64>,
    selected_caption: Signal<Option<usize>>,
    last_caption: Signal<Option<usize>>,
    caption_urls: Signal<Vec<CaptionEntry>>,
    mut show_player_settings: Signal<bool>,
    mut volume: Signal<f64>,
    mut sb_muted_active: Signal<bool>,
    mut controls_visible: Signal<bool>,
    mut cursor_hidden: Signal<bool>,
    mut scrub_frac: Signal<Option<f64>>,
    mut hover_frac: Signal<Option<f64>>,
    mut last_stage_swipe_at: Signal<Option<Instant>>,
    mut last_stage_tap: Signal<Option<(Instant, f64)>>,
    mut click_seq: Signal<u64>,
    osd_seq: Signal<u64>,
    osd_text: Signal<Option<(u64, String)>>,
    mut upnext_seq: Signal<u64>,
    mut upnext_countdown: Signal<Option<(u64, VideoItem, u8)>>,
) {
    let action = val.get("action").and_then(|v| v.as_str()).unwrap_or("");
    match action {
        "controls_vis" => {
            let vis = val.get("visible").and_then(|v| v.as_bool()).unwrap_or(true);
            let cur_hid = val
                .get("cursor_hidden")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if *controls_visible.peek() != vis {
                controls_visible.set(vis);
            }
            if *cursor_hidden.peek() != cur_hid {
                cursor_hidden.set(cur_hid);
            }
            return;
        }
        "scrub_move" => {
            let frac = val
                .get("frac")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            scrub_frac.set(Some(frac));
            hover_frac.set(Some(frac));
            return;
        }
        "scrub_end" => {
            let frac = val
                .get("frac")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            scrub_frac.set(None);
            hover_frac.set(None);
            cancel_upnext(upnext_seq, upnext_countdown);
            let dur = *player.duration.peek();
            if dur > 0.0 {
                player.current_time.set(frac * dur);
            }
            return;
        }
        "stage_swipe_done" => {
            last_stage_swipe_at.set(Some(Instant::now()));
            last_stage_tap.set(None);
            let next = *click_seq.peek() + 1;
            click_seq.set(next);
            return;
        }
        "toggle_shortcuts" => {
            let next = !*player.show_shortcuts.peek();
            player.show_shortcuts.set(next);
            return;
        }
        "nav_back" => {
            if *auth.show_auth_modal.peek() {
                auth.show_auth_modal.set(false);
            } else if *player.show_queue.peek() {
                player.show_queue.set(false);
            } else if *player.is_fullscreen.peek() {
                player.is_fullscreen.set(false);
                set_native_fullscreen(false);
            } else if nav.can_back() {
                nav.back();
            } else if matches!(nav.current(), Route::Watch { .. } | Route::Shorts { .. }) {
                nav.navigate(Route::Home);
            }
            return;
        }
        "nav_forward" => {
            if !*auth.show_auth_modal.peek() && nav.can_forward() {
                nav.forward();
            }
            return;
        }
        "escape_overlay" => {
            player.show_shortcuts.set(false);
            player.show_stats.set(false);
            show_player_settings.set(false);
            auth.show_auth_modal.set(false);
            player.show_queue.set(false);
            nav.bump_escape();
            return;
        }
        _ => {}
    }

    if action == "escape" {
        if *player.show_shortcuts.peek() {
            player.show_shortcuts.set(false);
        } else if *player.show_stats.peek() {
            player.show_stats.set(false);
        } else if *show_player_settings.peek() {
            show_player_settings.set(false);
        } else if *auth.show_auth_modal.peek() {
            auth.show_auth_modal.set(false);
        } else if *player.show_queue.peek() {
            player.show_queue.set(false);
        } else if *player.is_fullscreen.peek() {
            player.is_fullscreen.set(false);
            set_native_fullscreen(false);
        } else if *player.pip_window.peek() {
            player.pip_window.set(false);
            let st = ctx.store.settings_snapshot();
            set_pip_window(false, Some((st.window_width, st.window_height)));
        } else {
            nav.bump_escape();
        }
        return;
    }

    if *auth.show_auth_modal.peek()
        || *player.show_shortcuts.peek()
        || player.active.peek().is_none()
    {
        return;
    }

    match action {
        "play_pause" => {
            let was_playing = *player.playing.peek();
            let _ = document::eval("window.__ytPlayPause && window.__ytPlayPause();");
            let lang = nav.settings.peek().ui_language.clone();
            show_osd(
                osd_seq,
                osd_text,
                if was_playing {
                    tr(&lang, "Paused")
                } else {
                    tr(&lang, "Play")
                },
            );
        }
        "seek_rel" => {
            cancel_upnext(upnext_seq, upnext_countdown);
            let delta = val.get("delta").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let _ = document::eval(&format!(
                "const v = document.getElementById('yt-video'); if (v && isFinite(v.currentTime)) {{ const d = (isFinite(v.duration) && v.duration > 0) ? v.duration : (v.currentTime + {delta}); const target = Math.max(0, Math.min(d, v.currentTime + {delta})); v.currentTime = target; if (window.__ytAudio) window.__ytAudio.currentTime = target; }}"
            ));
            let label = if delta >= 0.0 {
                format!("+{}s", delta.round() as i64)
            } else {
                format!("{}s", delta.round() as i64)
            };
            show_osd(osd_seq, osd_text, label);
        }
        "frame_step" => {
            if !*player.playing.peek() {
                cancel_upnext(upnext_seq, upnext_countdown);
                let delta = val.get("delta").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let _ = document::eval(&format!(
                    "const v = document.getElementById('yt-video'); if (v && v.paused && isFinite(v.currentTime)) {{ const d = (isFinite(v.duration) && v.duration > 0) ? v.duration : (v.currentTime + {delta}); const target = Math.max(0, Math.min(d, v.currentTime + {delta})); v.currentTime = target; if (window.__ytAudio) window.__ytAudio.currentTime = target; }}"
                ));
                show_osd(
                    osd_seq,
                    osd_text,
                    if delta < 0.0 { "-1 frame" } else { "+1 frame" },
                );
            }
        }
        "seek_edge" => {
            let to_end = val.get("end").and_then(|v| v.as_bool()).unwrap_or(false);
            if to_end {
                let is_live = player.active.peek().as_ref().is_some_and(active_is_live);
                if is_live {
                    cancel_upnext(upnext_seq, upnext_countdown);
                    let _ = document::eval("window.__ytJumpToLive && window.__ytJumpToLive();");
                    let lang = nav.settings.peek().ui_language.clone();
                    show_osd(osd_seq, osd_text, tr(&lang, "Live"));
                } else {
                    let dur = *player.duration.peek();
                    if dur > 0.0 {
                        player.request_seek((dur - 0.1).max(0.0));
                        show_osd(osd_seq, osd_text, "End");
                    }
                }
            } else {
                player.request_seek(0.0);
                show_osd(osd_seq, osd_text, "0:00");
            }
        }
        "up" => {
            if matches!(nav.current(), Route::Shorts { .. }) {
                player.request_shorts_step(-1);
            } else {
                let next_v = (*volume.peek() + 5.0).clamp(0.0, 100.0);
                volume.set(next_v);
                if next_v > 0.0 {
                    player.muted.set(false);
                    if *sb_muted_active.peek() {
                        sb_muted_active.set(false);
                        let _ = document::eval("window.__ytOverrideSbMute && window.__ytOverrideSbMute();");
                    }
                }
                if let Ok(s) = ctx.store.update_settings(|s| s.volume = next_v) {
                    nav.settings.set((*s).clone());
                }
                show_osd(osd_seq, osd_text, format!("Vol {}%", next_v.round() as i64));
            }
        }
        "down" => {
            if matches!(nav.current(), Route::Shorts { .. }) {
                player.request_shorts_step(1);
            } else {
                let next_v = (*volume.peek() - 5.0).clamp(0.0, 100.0);
                volume.set(next_v);
                if let Ok(s) = ctx.store.update_settings(|s| s.volume = next_v) {
                    nav.settings.set((*s).clone());
                }
                show_osd(osd_seq, osd_text, format!("Vol {}%", next_v.round() as i64));
            }
        }
        "mute" => {
            let next_m = toggle_mute(ctx, nav, player, volume, sb_muted_active);
            let lang = nav.settings.peek().ui_language.clone();
            show_osd(
                osd_seq,
                osd_text,
                if next_m {
                    tr(&lang, "Mute")
                } else {
                    tr(&lang, "Unmute")
                },
            );
        }
        "fullscreen" => {
            toggle_fullscreen(ctx, player);
        }
        "theater" => {
            if matches!(nav.current(), Route::Watch { .. }) {
                let next_t = !*player.theater.peek();
                player.theater.set(next_t);
                if let Ok(s) = ctx.store.update_settings(|s| s.theater_mode = next_t) {
                    nav.settings.set((*s).clone());
                }
            }
        }
        "mini" => {
            if matches!(nav.current(), Route::Watch { .. } | Route::Shorts { .. }) {
                let was_forced = *player.force_mini.peek();
                if was_forced && matches!(nav.current(), Route::Watch { .. }) {
                    player.force_mini.set(false);
                } else {
                    if *player.is_fullscreen.peek() {
                        set_native_fullscreen(false);
                        player.is_fullscreen.set(false);
                    }
                    player.force_mini.set(false);
                    nav.minimize_to_previous_or_home();
                }
            } else {
                if *player.is_fullscreen.peek() {
                    set_native_fullscreen(false);
                    player.is_fullscreen.set(false);
                }
                let target = player
                    .active
                    .peek()
                    .as_ref()
                    .map(|a| (a.video.id.clone(), a.playlist_id.clone()));
                if let Some((vid, pl)) = target {
                    player.force_mini.set(false);
                    nav.navigate(Route::Watch {
                        video_id: vid,
                        playlist_id: pl,
                        start_secs: None,
                    });
                }
            }
        }
        "captions" => {
            let (pref, ui_lang, content_lang) = {
                let s = nav.settings.peek();
                (
                    s.captions_lang.clone(),
                    s.ui_language.clone(),
                    s.language.clone(),
                )
            };
            let caps = caption_urls.peek();
            let next = toggle_captions(
                &caps,
                &pref,
                &ui_lang,
                &content_lang,
                selected_caption,
                last_caption,
            );
            let label = match next.and_then(|i| caps.get(i)) {
                Some(c) => format!("{}: {}", tr(&ui_lang, "Captions"), c.name),
                None => format!("{}: {}", tr(&ui_lang, "Captions"), tr(&ui_lang, "Off")),
            };
            show_osd(osd_seq, osd_text, label);
        }
        "pct_seek" => {
            let digit = val.get("digit").and_then(|v| v.as_u64()).unwrap_or(0);
            let dur = *player.duration.peek();
            if dur > 0.0 {
                player.request_seek(dur * (digit as f64 / 10.0));
                show_osd(osd_seq, osd_text, format!("{}%", digit * 10));
            }
        }
        "chapter_prev" | "chapter_next" => {
            let mut chapters = player
                .active
                .peek()
                .as_ref()
                .and_then(|a| a.watch.as_ref())
                .map(|w| w.chapters.clone())
                .unwrap_or_default();
            if !chapters.is_empty() {
                chapters.sort_by(|a, b| a.start.total_cmp(&b.start));
                let cur = *player.current_time.peek();
                let cur_idx = chapters.iter().rposition(|c| c.start <= cur + 0.5);
                let target = if action == "chapter_prev" {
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
                    player.request_seek(start);
                    let label = if !ch.title.is_empty() {
                        ch.title.clone()
                    } else {
                        format_duration(start as u64)
                    };
                    show_osd(osd_seq, osd_text, label);
                }
            }
        }
        "speed_down" | "speed_up" => {
            if player.active.peek().as_ref().is_some_and(active_is_live) {
                let _ = document::eval("window.__ytSetSpeed && window.__ytSetSpeed(1.0);");
                show_osd(osd_seq, osd_text, "1x");
            } else {
                let cur = *selected_speed.peek();
                let cur_idx = SPEED_OPTIONS
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| (*a - cur).abs().total_cmp(&(*b - cur).abs()))
                    .map(|(i, _)| i)
                    .unwrap_or(3);
                let next_idx = if action == "speed_down" {
                    cur_idx.saturating_sub(1)
                } else {
                    (cur_idx + 1).min(SPEED_OPTIONS.len() - 1)
                };
                let next_spd = SPEED_OPTIONS[next_idx];
                selected_speed.set(next_spd);
                show_osd(osd_seq, osd_text, format!("{next_spd}x"));
            }
        }
        "next" => {
            if matches!(nav.current(), Route::Shorts { .. }) {
                player.request_shorts_step(1);
                return;
            }
            let s = *upnext_seq.peek() + 1;
            upnext_seq.set(s);
            upnext_countdown.set(None);
            let was_mini = *player.force_mini.peek();
            let hide_shorts = nav.settings.peek().hide_shorts;
            if let Some(next) = player.advance_next(true, hide_shorts)
                && matches!(nav.current(), Route::Watch { .. })
            {
                if was_mini {
                    player.force_mini.set(true);
                    player.keep_mini_once.set(true);
                }
                let next_pl = player
                    .active
                    .peek()
                    .as_ref()
                    .and_then(|a| a.playlist_id.clone());
                nav.navigate(Route::Watch {
                    video_id: next.id,
                    playlist_id: next_pl,
                    start_secs: None,
                });
            }
        }
        "prev" => {
            if matches!(nav.current(), Route::Shorts { .. }) {
                player.request_shorts_step(-1);
                return;
            }
            let s = *upnext_seq.peek() + 1;
            upnext_seq.set(s);
            upnext_countdown.set(None);
            let was_mini = *player.force_mini.peek();
            if let Some(prev) = player.step_prev()
                && matches!(nav.current(), Route::Watch { .. })
            {
                if was_mini {
                    player.force_mini.set(true);
                    player.keep_mini_once.set(true);
                }
                let prev_pl = player
                    .active
                    .peek()
                    .as_ref()
                    .and_then(|a| a.playlist_id.clone());
                nav.navigate(Route::Watch {
                    video_id: prev.id,
                    playlist_id: prev_pl,
                    start_secs: None,
                });
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn trigger_sb_vote(
    services: yt_services::ServicesClient,
    sb_server: String,
    uuid: String,
    sb_user_id: String,
    up: bool,
    mut sb_vote_seq: Signal<u64>,
    mut sb_vote_status: Signal<Option<(u64, String, String)>>,
    ui_lang: String,
) {
    if uuid.is_empty() {
        return;
    }
    let seq = *sb_vote_seq.peek() + 1;
    sb_vote_seq.set(seq);
    spawn(async move {
        let msg = match services
            .sponsor_vote(&sb_server, &uuid, &sb_user_id, up)
            .await
        {
            Ok(()) => tr(&ui_lang, if up { "Upvoted" } else { "Downvoted" }).to_string(),
            Err(e) => e.to_string(),
        };
        if *sb_vote_seq.peek() == seq {
            sb_vote_status.set(Some((seq, uuid, msg)));
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        if *sb_vote_seq.peek() == seq {
            sb_vote_status.set(None);
        }
    });
}

#[component]
pub fn PersistentPlayer() -> Element {
    let ctx = use_context::<AppContext>();
    let mut nav = use_context::<NavState>();
    let mut auth = use_context::<AuthState>();
    let mut player = use_context::<PlayerState>();

    let initial_settings = nav.settings.peek().clone();
    let mut selected_quality = use_signal(|| initial_settings.default_quality);
    let mut selected_audio = use_signal(|| None::<String>);
    let mut selected_speed = use_signal(|| (*player.playback_rate.peek()).clamp(0.25, 3.0));
    let mut selected_caption = use_signal(|| None::<usize>);
    let mut last_caption = use_signal(|| None::<usize>);
    let mut translate_lang = use_signal(String::new);
    let mut show_player_settings = use_signal(|| false);
    let mut volume = use_signal(|| (*player.volume.peek() * 100.0).clamp(0.0, 100.0));
    let mut active_codec_pref = use_signal(|| initial_settings.codec_pref.clone());
    let mut prev_settings_vol = use_signal(|| initial_settings.volume);
    let mut prev_settings_speed = use_signal(|| initial_settings.default_speed);
    let mut sb_toast = use_signal(|| None::<(String, String, f64)>);
    let sb_vote_seq = use_signal(|| 0u64);
    let sb_vote_status = use_signal(|| None::<(u64, String, String)>);
    let mut sb_submit_open = use_signal(|| false);
    let mut sb_mark_start = use_signal(|| None::<f64>);
    let mut sb_mark_end = use_signal(|| None::<f64>);
    let mut sb_submit_cat = use_signal(|| "sponsor".to_string());
    let mut sb_submitting = use_signal(|| false);
    let mut sb_submit_msg = use_signal(|| None::<(bool, String)>);
    let mut sb_fetched_key = use_signal(|| None::<(u64, String, Vec<String>)>);
    let mut sb_muted_active = use_signal(|| false);
    let mut sleep_preset = use_signal(|| "off".to_string());
    let mut sleep_ui_tick = use_signal(|| 0u64);
    let mut upnext_countdown = use_signal(|| None::<(u64, VideoItem, u8)>);
    let mut upnext_seq = use_signal(|| 0u64);
    let mut playback_error = use_signal(|| None::<String>);
    let mut playback_stats = use_signal(|| None::<(String, String, String)>);
    let mut actual_video_res = use_signal(|| (0u32, 0u32));

    let mut caption_urls = use_signal(Vec::<CaptionEntry>::new);
    let mut storyboard_sheets = use_signal(Vec::<String>::new);
    let mut storyboard_registered = use_signal(|| false);
    let mut quality_options = use_signal(Vec::<u32>::new);
    let mut audio_options = use_signal(Vec::<String>::new);
    let mut heatmap_path = use_signal(|| None::<String>);
    let mut offline_target = use_signal(|| None::<OfflineTarget>);

    let mut loaded_key = use_signal(|| (0u64, 0u64, 0u64));
    let mut last_engine_loaded = use_signal(|| (0u64, 0u64, 0u64));
    let mut failed_sources = use_signal(Vec::<yt_core::StreamSource>::new);
    let mut same_source_refreshed = use_signal(|| false);
    let mut force_skip_hls = use_signal(|| false);
    let mut fallback_codec_override = use_signal(|| None::<String>);
    let mut pending_net_refresh = use_signal(|| false);
    let mut track_switch_gen = use_signal(|| 0u64);
    let mut playing_since = use_signal(|| None::<Instant>);
    let mut last_net_reload_at = use_signal(|| None::<Instant>);
    #[cfg(target_os = "android")]
    let mut last_android_svc_key =
        use_signal(|| None::<(bool, String, String, String, String, bool, bool, bool, i64, i32)>);
    let mut fallback_in_flight = use_signal(|| false);
    let mut fallback_gen = use_signal(|| 0u64);
    let mut prev_epoch = use_signal(|| 0u64);
    let mut prev_tick = use_signal(|| 0u64);
    let mut engine_seq = use_signal(|| 0u64);
    let mut wt_tx = use_signal(|| None::<mpsc::UnboundedSender<WatchtimeEvent>>);
    let mut wt_auth_ver = use_signal(|| *auth.version.peek());

    let seek_el = use_signal(|| None::<Rc<MountedData>>);
    let seek_rect = use_signal(|| (0.0_f64, 0.0_f64));
    let mut hover_frac = use_signal(|| None::<f64>);
    let mut scrub_frac = use_signal(|| None::<f64>);
    let mut buffered_secs = use_signal(|| 0.0_f64);
    let mut buffering = use_signal(|| false);

    let mut controls_visible = use_signal(|| true);
    let mut cursor_hidden = use_signal(|| false);
    let mut shell_el = use_signal(|| None::<Rc<MountedData>>);
    let mut shell_rect = use_signal(|| (0.0_f64, 0.0_f64));
    let mut last_pointer_is_touch = use_signal(|| false);
    let mut last_stage_tap = use_signal(|| None::<(Instant, f64)>);
    let mut last_dbl_seek_at = use_signal(|| None::<Instant>);
    let last_stage_swipe_at = use_signal(|| None::<Instant>);
    let mut click_seq = use_signal(|| 0u64);
    let osd_seq = use_signal(|| 0u64);
    let osd_text = use_signal(|| None::<(u64, String)>);

    let ctx_hook = ctx.clone();
    use_hook(move || {
        let script = r#"
            window.__ytSeek = (t) => {
                const v = document.getElementById('yt-video');
                if (v && isFinite(t)) {
                    window.__ytTrackSwitchTime = null;
                    const d = (isFinite(v.duration) && v.duration > 0) ? v.duration : t;
                    const target = Math.max(0, Math.min(d, t));
                    v.currentTime = target;
                    if (window.__ytAudio) {
                        try { window.__ytAudio.currentTime = target; } catch (_) {}
                    }
                }
            };
            window.__ytDuckGain = typeof window.__ytDuckGain === 'number' ? window.__ytDuckGain : 1.0;
            window.__ytUserPause = () => {
                const v = document.getElementById('yt-video');
                if (v) {
                    v.dataset.ytUserPaused = '1';
                    delete v.dataset.ytFocusPaused;
                    if (!v.paused) v.pause();
                }
                if (window.__ytAudio) {
                    try { window.__ytAudio.pause(); } catch (_) {}
                }
            };
            window.__ytFocusPause = () => {
                const v = document.getElementById('yt-video');
                if (v) {
                    v.dataset.ytFocusPaused = '1';
                    if (!v.paused) v.pause();
                }
                if (window.__ytAudio) {
                    try { window.__ytAudio.pause(); } catch (_) {}
                }
            };
            window.__ytFocusResume = () => {
                const v = document.getElementById('yt-video');
                if (!v) return;
                delete v.dataset.ytFocusPaused;
                if (v.dataset.ytUserPaused !== '1' && !v.ended) {
                    if (window.__ytSafePlay) {
                        window.__ytSafePlay(v, 3);
                        if (window.__ytAudio) window.__ytSafePlay(window.__ytAudio, 3);
                    } else {
                        v.play().catch(() => {});
                        if (window.__ytAudio) window.__ytAudio.play().catch(() => {});
                    }
                }
            };
            window.__ytResumePlayback = () => {
                const v = document.getElementById('yt-video');
                if (!v) return;
                delete v.dataset.ytUserPaused;
                delete v.dataset.ytFocusPaused;
                if (window.__ytSafePlay) {
                    window.__ytSafePlay(v, 3);
                    if (window.__ytAudio) window.__ytSafePlay(window.__ytAudio, 3);
                } else {
                    v.play().catch(() => {});
                    if (window.__ytAudio) window.__ytAudio.play().catch(() => {});
                }
            };
            window.__ytPause = () => {
                window.__ytUserPause && window.__ytUserPause();
            };
            window.__ytPlayPause = () => {
                const v = document.getElementById('yt-video');
                if (!v) return;
                if (v.paused || v.ended) {
                    window.__ytResumePlayback();
                } else {
                    window.__ytUserPause();
                }
            };
            window.__ytSetDuck = (ducked) => {
                window.__ytDuckGain = ducked ? 0.25 : 1.0;
                window.__ytApplyVol && window.__ytApplyVol();
            };
            window.__ytSetAndroidBg = (bg) => {
                window.__ytAndroidBg = !!bg;
                if (!bg && window.__ytSendStateNow) window.__ytSendStateNow();
            };
            window.__ytSetSpeed = (s) => {
                const v = document.getElementById('yt-video');
                if (v && isFinite(s) && s > 0) {
                    const eff = window.__ytIsLive ? 1.0 : s;
                    v.playbackRate = eff;
                    if (window.__ytAudio) window.__ytAudio.playbackRate = eff;
                }
            };
            window.__ytSetVol = (vol, isMuted) => {
                const v = document.getElementById('yt-video');
                if (!v) return;
                if (isFinite(vol)) {
                    const clamped = Math.max(0, Math.min(1, vol));
                    window.__ytUserVol = clamped;
                    if (window.__ytApplyVol) {
                        window.__ytApplyVol();
                    } else {
                        const eff = Math.max(0, Math.min(1, clamped * (window.__ytDuckGain ?? 1.0)));
                        v.volume = eff;
                        if (window.__ytAudio) window.__ytAudio.volume = eff;
                    }
                }
                window.__ytUserMuted = !!isMuted;
                if (!window.__ytMutedBySb) {
                    v.muted = !!isMuted;
                    if (window.__ytAudio) window.__ytAudio.muted = !!isMuted;
                }
            };
            window.__ytSetCaption = (idx) => {
                window.__ytWantCaption = idx;
                const v = document.getElementById('yt-video');
                if (!v || !v.textTracks) return;
                for (let i = 0; i < v.textTracks.length; i++) {
                    v.textTracks[i].mode = (i === idx) ? 'showing' : 'disabled';
                }
            };
            window.__ytUnskip = (uuid, t) => {
                if (!window.__ytSkippedIds) window.__ytSkippedIds = new Set();
                window.__ytSkippedIds.add(uuid);
                window.__ytSeek && window.__ytSeek(t);
            };
            let seekRippleTimer = 0;
            window.__ytShowSeekRipple = (side, secs) => {
                const el = document.getElementById('yt-seek-ripple');
                if (!el) return;
                const dir = side === 'left' ? 'left' : 'right';
                el.dataset.side = dir;
                el.textContent = dir === 'left' ? ('« ' + secs + 's') : (secs + 's »');
                el.classList.remove('active');
                void el.offsetWidth;
                el.classList.add('active');
                if (seekRippleTimer) clearTimeout(seekRippleTimer);
                seekRippleTimer = setTimeout(() => {
                    el.classList.remove('active');
                    seekRippleTimer = 0;
                }, 600);
            };

            window.__ytIdleTimer = window.__ytIdleTimer || 0;
            window.__ytCtrlVisible = true;
            window.__ytCursorHidden = false;
            const setCtrlVis = (vis, curHidden) => {
                const shell = document.getElementById('yt-player-shell');
                if (shell) {
                    shell.classList.toggle('controls-visible', !!vis);
                    shell.classList.toggle('cursor-hidden', !!curHidden);
                }
                if (window.__ytCtrlVisible !== !!vis || window.__ytCursorHidden !== !!curHidden) {
                    const becameVisible = !window.__ytCtrlVisible && !!vis;
                    window.__ytCtrlVisible = !!vis;
                    window.__ytCursorHidden = !!curHidden;
                    dioxus.send({ action: 'controls_vis', visible: !!vis, cursor_hidden: !!curHidden });
                    if (becameVisible && window.__ytSendStateNow) {
                        window.__ytSendStateNow();
                    }
                }
            };
            const isPlayerInteracting = () => !!(window.__ytBarScrubbing || window.__ytStageSwipeActive);
            window.__ytTouchControls = () => {
                setCtrlVis(true, false);
                if (window.__ytIdleTimer) {
                    clearTimeout(window.__ytIdleTimer);
                    window.__ytIdleTimer = 0;
                }
                const v = document.getElementById('yt-video');
                const isPlaying = v && !v.paused && !v.ended;
                if (isPlaying) {
                    window.__ytIdleTimer = setTimeout(() => {
                        const vid = document.getElementById('yt-video');
                        if (!vid || vid.paused || vid.ended || isPlayerInteracting()) return;
                        const appShell = document.querySelector('.app-shell');
                        const isFs = !!(appShell && appShell.classList.contains('native-fullscreen'));
                        setCtrlVis(false, isFs);
                    }, 2500);
                }
            };
            window.__ytHideControlsNow = (force) => {
                if (isPlayerInteracting()) return;
                const v = document.getElementById('yt-video');
                if (!v || v.paused || v.ended) return;
                const appShell = document.querySelector('.app-shell');
                const isFs = !!(appShell && appShell.classList.contains('native-fullscreen'));
                if (!force && isFs) return;
                if (window.__ytIdleTimer) {
                    clearTimeout(window.__ytIdleTimer);
                    window.__ytIdleTimer = 0;
                }
                setCtrlVis(false, isFs);
            };

            window.__ytBarScrubbing = false;
            window.__ytStageSwipeActive = false;
            window.__ytScrubbing = false;
            let scrubFrac = 0;
            const calcScrubFrac = (clientX) => {
                const el = document.getElementById('yt-seek-wrap');
                if (!el) return 0;
                const r = el.getBoundingClientRect();
                if (r.width <= 1) return 0;
                return Math.max(0, Math.min(1, (clientX - r.left) / r.width));
            };
            window.__ytStartScrub = (clientX) => {
                const el = document.getElementById('yt-seek-wrap');
                if (!el) return;
                window.__ytBarScrubbing = true;
                window.__ytScrubbing = true;
                el.classList.add('scrubbing');
                scrubFrac = calcScrubFrac(clientX);
                dioxus.send({ action: 'scrub_move', frac: scrubFrac });
            };
            const onScrubMove = (e) => {
                if (!window.__ytBarScrubbing) return;
                if (typeof e.clientX === 'number') {
                    scrubFrac = calcScrubFrac(e.clientX);
                }
                window.__ytTouchControls();
                dioxus.send({ action: 'scrub_move', frac: scrubFrac });
            };
            const onScrubUp = (e) => {
                if (!window.__ytBarScrubbing) return;
                window.__ytBarScrubbing = false;
                window.__ytScrubbing = !!window.__ytStageSwipeActive;
                const el = document.getElementById('yt-seek-wrap');
                if (el) el.classList.remove('scrubbing');
                if (e.type !== 'pointercancel' && typeof e.clientX === 'number') {
                    scrubFrac = calcScrubFrac(e.clientX);
                }
                const v = document.getElementById('yt-video');
                if (v && isFinite(v.duration) && v.duration > 0) {
                    window.__ytSeek(scrubFrac * v.duration);
                }
                dioxus.send({ action: 'scrub_end', frac: scrubFrac });
            };
            if (window.__ytScrubMoveListener) window.removeEventListener('mousemove', window.__ytScrubMoveListener);
            if (window.__ytScrubUpListener) window.removeEventListener('mouseup', window.__ytScrubUpListener);
            if (window.__ytScrubPtrMoveListener) window.removeEventListener('pointermove', window.__ytScrubPtrMoveListener);
            if (window.__ytScrubPtrUpListener) window.removeEventListener('pointerup', window.__ytScrubPtrUpListener);
            if (window.__ytScrubPtrCancelListener) window.removeEventListener('pointercancel', window.__ytScrubPtrCancelListener);
            if (typeof PointerEvent !== 'undefined') {
                window.__ytScrubPtrMoveListener = onScrubMove;
                window.__ytScrubPtrUpListener = onScrubUp;
                window.__ytScrubPtrCancelListener = onScrubUp;
                window.addEventListener('pointermove', onScrubMove);
                window.addEventListener('pointerup', onScrubUp);
                window.addEventListener('pointercancel', onScrubUp);
            } else {
                window.__ytScrubMoveListener = onScrubMove;
                window.__ytScrubUpListener = onScrubUp;
                window.addEventListener('mousemove', onScrubMove);
                window.addEventListener('mouseup', onScrubUp);
            }

            window.__ytLastTouchAt = window.__ytLastTouchAt || 0;
            window.__ytSuppressClickUntil = 0;

            const onShellPointerDown = (e) => {
                const shell = document.getElementById('yt-player-shell');
                if (shell && (e.target instanceof Element) && shell.contains(e.target)) {
                    window.__ytLastPointerType = e.pointerType || 'mouse';
                    if (e.pointerType === 'touch' || e.pointerType === 'pen') {
                        window.__ytLastTouchAt = Date.now();
                    }
                }
            };
            if (window.__ytShellPtrDownListener) document.removeEventListener('pointerdown', window.__ytShellPtrDownListener, true);
            window.__ytShellPtrDownListener = onShellPointerDown;
            document.addEventListener('pointerdown', onShellPointerDown, { capture: true, passive: true });

            let lastShellMoveAt = 0;
            const onShellMouseMove = (e) => {
                if (Date.now() - (window.__ytLastTouchAt || 0) < 1000) return;
                const shell = document.getElementById('yt-player-shell');
                if (shell && (e.target instanceof Element) && shell.contains(e.target)) {
                    const now = Date.now();
                    if (now - lastShellMoveAt < 150) return;
                    lastShellMoveAt = now;
                    window.__ytLastPointerType = 'mouse';
                    window.__ytTouchControls();
                }
            };
            if (window.__ytShellMoveListener) document.removeEventListener('mousemove', window.__ytShellMoveListener);
            window.__ytShellMoveListener = onShellMouseMove;
            document.addEventListener('mousemove', onShellMouseMove, { passive: true });

            const fmtSwipeTime = (sec) => {
                const total = Math.max(0, Math.floor(sec || 0));
                const h = Math.floor(total / 3600);
                const m = Math.floor((total % 3600) / 60);
                const s = total % 60;
                if (h > 0) return `${h}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
                return `${m}:${String(s).padStart(2, '0')}`;
            };
            const updateSwipeHud = (active, target, dur, delta) => {
                const hud = document.getElementById('yt-swipe-hud');
                if (!hud) return;
                if (active) {
                    hud.classList.add('active');
                    hud.setAttribute('data-active', '1');
                } else {
                    hud.classList.remove('active');
                    hud.removeAttribute('data-active');
                    return;
                }
                const deltaEl = document.getElementById('yt-swipe-delta');
                const timeEl = document.getElementById('yt-swipe-time');
                const fillEl = document.getElementById('yt-swipe-fill');
                if (deltaEl) {
                    const rounded = Math.round(delta);
                    const sign = rounded >= 0 ? '+' : '-';
                    deltaEl.textContent = `${sign}${fmtSwipeTime(Math.abs(rounded))}`;
                }
                if (timeEl) timeEl.textContent = `${fmtSwipeTime(target)} / ${fmtSwipeTime(dur)}`;
                if (fillEl && dur > 0) {
                    const pct = Math.max(0, Math.min(100, (target / dur) * 100));
                    fillEl.style.width = `${pct.toFixed(2)}%`;
                }
            };
            const setStageScrubPreview = (pct) => {
                const pctStr = `${Math.max(0, Math.min(100, pct)).toFixed(2)}%`;
                const sw = document.getElementById('yt-seek-wrap');
                if (sw) {
                    sw.classList.add('scrubbing');
                    const fill = sw.querySelector('.seek-fill');
                    const thumb = sw.querySelector('.seek-thumb');
                    if (fill) fill.style.width = pctStr;
                    if (thumb) thumb.style.left = pctStr;
                }
                const sp = document.getElementById('yt-shorts-progress');
                if (sp) {
                    const sfill = sp.querySelector('.shorts-progress-fill');
                    if (sfill) sfill.style.width = pctStr;
                }
            };
            const clearStageScrubPreview = () => {
                const sw = document.getElementById('yt-seek-wrap');
                if (sw) sw.classList.remove('scrubbing');
            };
            const isTimeBuffered = (media, sec) => {
                if (!media || !media.buffered || !isFinite(sec)) return false;
                try {
                    for (let i = 0; i < media.buffered.length; i++) {
                        if (sec >= media.buffered.start(i) - 0.25 && sec <= media.buffered.end(i) + 0.25) {
                            return true;
                        }
                    }
                } catch (_) {}
                return false;
            };
            const findWatchScrollContainer = () => {
                const appShell = document.querySelector('.app-shell');
                if (appShell && (appShell.classList.contains('native-fullscreen') || appShell.classList.contains('pip-window'))) {
                    return null;
                }
                if (document.getElementById('yt-shorts-player-slot')) return null;
                const el = document.getElementById('yt-main-scroll') || document.querySelector('.main-scroll');
                if (el && (el.scrollHeight - el.clientHeight) > 1) return el;
                const docEl = document.scrollingElement || document.documentElement;
                if (docEl && (docEl.scrollHeight - docEl.clientHeight) > 1) return docEl;
                return el;
            };

            let scrollMomentumRaf = 0;
            const stopScrollMomentum = () => {
                if (scrollMomentumRaf) {
                    cancelAnimationFrame(scrollMomentumRaf);
                    scrollMomentumRaf = 0;
                }
            };
            const startScrollMomentum = (scrollEl, initVelY) => {
                stopScrollMomentum();
                if (!scrollEl || Math.abs(initVelY) <= 0.12) return;
                let vel = Math.max(-4.5, Math.min(4.5, initVelY));
                let prevTs = performance.now();
                const step = (ts) => {
                    const dt = Math.min(32, Math.max(4, ts - prevTs));
                    prevTs = ts;
                    const prevTop = scrollEl.scrollTop;
                    scrollEl.scrollTop = prevTop + vel * dt;
                    vel *= Math.pow(0.93, dt / 16);
                    if (Math.abs(vel) < 0.05 || Math.abs(scrollEl.scrollTop - prevTop) < 0.1) {
                        scrollMomentumRaf = 0;
                        return;
                    }
                    scrollMomentumRaf = requestAnimationFrame(step);
                };
                scrollMomentumRaf = requestAnimationFrame(step);
            };

            const initialSwipeState = () => ({
                mode: 'idle',
                pointerId: null,
                startX: 0,
                startY: 0,
                lockX: 0,
                lastX: 0,
                lastY: 0,
                lastMoveAt: 0,
                velY: 0,
                shellWidth: 320,
                startTime: 0,
                duration: 0,
                canSeek: false,
                targetTime: 0,
                didPreviewSeek: false,
                lastPreviewSeekAt: 0,
                scrollEl: null,
                isShorts: false,
            });
            let swipeState = initialSwipeState();

            const snapBackShortsHost = (fromDy) => {
                window.__ytShortsDragging = false;
                const host = document.getElementById('yt-player-host');
                if (!host) return;
                const base = window.__ytDockPos || { x: 0, y: 0 };
                const targetTf = 'translate3d(' + base.x + 'px, ' + base.y + 'px, 0)';
                if (host.classList.contains('mode-docked') && document.fullscreenElement !== host) {
                    host.style.transform = targetTf;
                    const reduced = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
                    if (!reduced && Math.abs(fromDy) > 1 && typeof host.animate === 'function') {
                        if (window.__ytShortsSnapAnim) {
                            try { window.__ytShortsSnapAnim.cancel(); } catch (_) {}
                        }
                        const startTf = 'translate3d(' + base.x + 'px, ' + (base.y + fromDy * 0.42) + 'px, 0)';
                        const anim = host.animate(
                            [{ transform: startTf }, { transform: targetTf }],
                            { duration: 180, easing: 'cubic-bezier(0.23, 1, 0.32, 1)' }
                        );
                        window.__ytShortsSnapAnim = anim;
                        anim.onfinish = () => {
                            if (window.__ytShortsSnapAnim === anim) window.__ytShortsSnapAnim = null;
                        };
                    }
                }
            };

            const releaseStageCapture = (pid) => {
                if (pid === null || pid === undefined) return;
                const shell = document.getElementById('yt-player-shell');
                if (!shell) return;
                try {
                    if (shell.hasPointerCapture && shell.hasPointerCapture(pid)) {
                        shell.releasePointerCapture(pid);
                    }
                } catch (_) {}
            };

            const resetStageSwipe = (commitToStart) => {
                stopScrollMomentum();
                const hadSeeking = swipeState.mode === 'seeking';
                const hadShortsVertical = swipeState.mode === 'vertical' && swipeState.isShorts;
                const lastDy = swipeState.lastY - swipeState.startY;
                const shouldRevert = commitToStart && hadSeeking && swipeState.didPreviewSeek;
                const startT = swipeState.startTime;
                const pid = swipeState.pointerId;
                swipeState = initialSwipeState();
                window.__ytStageSwipeActive = false;
                window.__ytScrubbing = !!window.__ytBarScrubbing;
                updateSwipeHud(false, 0, 0, 0);
                clearStageScrubPreview();
                releaseStageCapture(pid);
                if (hadShortsVertical) {
                    snapBackShortsHost(lastDy);
                }
                if (shouldRevert) {
                    window.__ytSeek(startT);
                }
            };
            window.__ytResetStageSwipe = () => resetStageSwipe(false);

            const onStagePtrDown = (e) => {
                if (e.pointerType !== 'touch' && e.pointerType !== 'pen') return;
                stopScrollMomentum();
                if (swipeState.pointerId !== null && swipeState.pointerId !== e.pointerId) {
                    if (swipeState.mode === 'seeking' || swipeState.mode === 'vertical') {
                        window.__ytSuppressClickUntil = Date.now() + 350;
                        dioxus.send({ action: 'stage_swipe_done' });
                    }
                    resetStageSwipe(true);
                    return;
                }
                if (window.__ytBarScrubbing) return;
                const shell = document.getElementById('yt-player-shell');
                if (!shell || !(e.target instanceof Element) || !shell.contains(e.target)) return;
                const host = document.getElementById('yt-player-host');
                if (host && (host.classList.contains('mode-mini') || host.classList.contains('mode-hidden'))) return;
                if (e.target.closest('#yt-seek-wrap, .seek-wrap, .ctrl-row, .player-settings-pop, .player-status-overlay, .upnext-overlay, .shorts-progress-bar, .shorts-rail, .shorts-overlay-meta, .shorts-comments-drawer, .sb-manual-skip, button, input, select, a, [role="button"]')) {
                    return;
                }
                const v = document.getElementById('yt-video');
                const dur = (v && isFinite(v.duration) && v.duration > 0) ? v.duration : 0;
                const cur = (v && isFinite(v.currentTime)) ? v.currentTime : 0;
                const rect = shell.getBoundingClientRect();
                const now = Date.now();
                window.__ytLastTouchAt = now;
                window.__ytLastPointerType = 'touch';
                swipeState = {
                    mode: 'pending',
                    pointerId: e.pointerId,
                    startX: e.clientX,
                    startY: e.clientY,
                    lockX: e.clientX,
                    lastX: e.clientX,
                    lastY: e.clientY,
                    lastMoveAt: now,
                    velY: 0,
                    shellWidth: Math.max(rect.width, 200),
                    startTime: cur,
                    duration: dur,
                    canSeek: dur > 0,
                    targetTime: cur,
                    didPreviewSeek: false,
                    lastPreviewSeekAt: 0,
                    scrollEl: null,
                    isShorts: false,
                };
            };

            const onStagePtrMove = (e) => {
                if (swipeState.pointerId === null || e.pointerId !== swipeState.pointerId) return;
                if (swipeState.mode === 'idle') return;
                const now = Date.now();
                const dx = e.clientX - swipeState.startX;
                const dy = e.clientY - swipeState.startY;
                const stepDy = e.clientY - swipeState.lastY;
                const dt = Math.max(1, now - swipeState.lastMoveAt);
                swipeState.lastX = e.clientX;
                swipeState.lastY = e.clientY;
                swipeState.lastMoveAt = now;

                if (swipeState.mode === 'pending') {
                    if (Math.hypot(dx, dy) < 8) return;
                    const shell = document.getElementById('yt-player-shell');
                    if (Math.abs(dx) >= Math.abs(dy) * 1.1 && swipeState.canSeek) {
                        const v = document.getElementById('yt-video');
                        const freshCur = (v && isFinite(v.currentTime)) ? v.currentTime : swipeState.startTime;
                        swipeState.mode = 'seeking';
                        swipeState.lockX = e.clientX;
                        swipeState.startTime = freshCur;
                        swipeState.targetTime = freshCur;
                        window.__ytStageSwipeActive = true;
                        window.__ytScrubbing = true;
                        window.__ytTouchControls();
                        if (shell) {
                            try { shell.setPointerCapture(e.pointerId); } catch (_) {}
                        }
                    } else if (Math.abs(dy) > Math.abs(dx) * 1.15) {
                        swipeState.mode = 'vertical';
                        swipeState.isShorts = document.getElementById('yt-shorts-player-slot') !== null;
                        swipeState.scrollEl = swipeState.isShorts ? null : findWatchScrollContainer();
                        if (shell) {
                            try { shell.setPointerCapture(e.pointerId); } catch (_) {}
                        }
                        if (swipeState.isShorts) {
                            const host = document.getElementById('yt-player-host');
                            if (host && document.fullscreenElement !== host) {
                                if (window.__ytShortsSnapAnim) {
                                    try { window.__ytShortsSnapAnim.cancel(); } catch (_) {}
                                    window.__ytShortsSnapAnim = null;
                                }
                                window.__ytShortsDragging = true;
                                const base = window.__ytDockPos || { x: 0, y: 0 };
                                host.style.transform = 'translate3d(' + base.x + 'px, ' + (base.y + dy * 0.42) + 'px, 0)';
                            }
                        } else if (swipeState.scrollEl && dy !== 0) {
                            swipeState.scrollEl.scrollTop -= dy;
                            swipeState.velY = Math.max(-4.5, Math.min(4.5, (-dy) / Math.max(dt, 16)));
                        }
                        return;
                    } else {
                        return;
                    }
                }

                if (swipeState.mode === 'vertical') {
                    if (swipeState.isShorts) {
                        const host = document.getElementById('yt-player-host');
                        if (host && document.fullscreenElement !== host) {
                            const base = window.__ytDockPos || { x: 0, y: 0 };
                            host.style.transform = 'translate3d(' + base.x + 'px, ' + (base.y + dy * 0.42) + 'px, 0)';
                        }
                    } else if (swipeState.scrollEl && stepDy !== 0) {
                        swipeState.scrollEl.scrollTop -= stepDy;
                        const instV = (-stepDy) / dt;
                        swipeState.velY = swipeState.velY * 0.45 + instV * 0.55;
                    }
                    return;
                }

                if (swipeState.mode === 'seeking') {
                    if (e.cancelable) e.preventDefault();
                    const dur = swipeState.duration;
                    if (dur <= 0) return;
                    const spanSec = dur <= 60
                        ? dur
                        : (dur <= 600
                            ? Math.min(dur, Math.max(60, dur * 0.35))
                            : Math.min(dur, Math.min(Math.max(dur * 0.18, 120), 240)));
                    const effDx = e.clientX - swipeState.lockX;
                    const nextTime = Math.max(0, Math.min(dur, swipeState.startTime + (effDx / swipeState.shellWidth) * spanSec));
                    swipeState.targetTime = nextTime;
                    updateSwipeHud(true, nextTime, dur, nextTime - swipeState.startTime);
                    setStageScrubPreview((nextTime / dur) * 100);
                    window.__ytTouchControls();

                    const v = document.getElementById('yt-video');
                    if (v && isTimeBuffered(v, nextTime) && (now - swipeState.lastPreviewSeekAt >= 120)) {
                        swipeState.lastPreviewSeekAt = now;
                        swipeState.didPreviewSeek = true;
                        try { v.currentTime = nextTime; } catch (_) {}
                        if (window.__ytAudio && isTimeBuffered(window.__ytAudio, nextTime)) {
                            try { window.__ytAudio.currentTime = nextTime; } catch (_) {}
                        }
                    }
                }
            };

            const onStagePtrEnd = (e) => {
                if (swipeState.pointerId === null || e.pointerId !== swipeState.pointerId) return;
                window.__ytLastTouchAt = Date.now();
                const pid = swipeState.pointerId;
                const mode = swipeState.mode;
                const dur = swipeState.duration;
                const canSeek = swipeState.canSeek;
                const startTime = swipeState.startTime;
                const targetTime = swipeState.targetTime;
                const didPreview = swipeState.didPreviewSeek;
                const totalDx = e.clientX - swipeState.startX;
                const totalDy = e.clientY - swipeState.startY;
                const scrollEl = swipeState.scrollEl;
                const velY = swipeState.velY;
                const wasShorts = swipeState.isShorts;

                swipeState = initialSwipeState();
                releaseStageCapture(pid);

                if (mode === 'seeking') {
                    window.__ytStageSwipeActive = false;
                    window.__ytScrubbing = !!window.__ytBarScrubbing;
                    window.__ytSuppressClickUntil = Date.now() + 450;
                    updateSwipeHud(false, 0, 0, 0);
                    clearStageScrubPreview();
                    const movedEnough = Math.abs(targetTime - startTime) >= 0.5;
                    const commitTime = (e.type === 'pointercancel' && !movedEnough) ? startTime : targetTime;
                    if (canSeek && dur > 0) {
                        if (e.type !== 'pointercancel' || movedEnough || didPreview) {
                            window.__ytSeek(commitTime);
                        }
                        dioxus.send({ action: 'scrub_end', frac: commitTime / dur });
                    }
                    dioxus.send({ action: 'stage_swipe_done' });
                    window.__ytTouchControls();
                } else if (mode === 'vertical') {
                    window.__ytSuppressClickUntil = Date.now() + 350;
                    dioxus.send({ action: 'stage_swipe_done' });
                    if (wasShorts) {
                        snapBackShortsHost(totalDy);
                        if (e.type === 'pointerup' && Math.abs(totalDy) >= 48 && Math.abs(totalDy) > Math.abs(totalDx) * 1.25) {
                            dioxus.send({ action: totalDy < 0 ? 'down' : 'up' });
                        }
                    } else if (scrollEl && Math.abs(velY) > 0.12) {
                        startScrollMomentum(scrollEl, velY);
                    }
                }
            };

            const onStageTouchMove = (e) => {
                if ((swipeState.mode === 'seeking' || swipeState.mode === 'vertical') && e.cancelable) {
                    e.preventDefault();
                }
            };

            if (window.__ytSwipeStartListener) document.removeEventListener('touchstart', window.__ytSwipeStartListener, true);
            if (window.__ytSwipeMoveListener) document.removeEventListener('touchmove', window.__ytSwipeMoveListener);
            if (window.__ytSwipeEndListener) document.removeEventListener('touchend', window.__ytSwipeEndListener);
            if (window.__ytSwipeCancelListener) document.removeEventListener('touchcancel', window.__ytSwipeCancelListener);
            if (window.__ytSwipePtrDownListener) document.removeEventListener('pointerdown', window.__ytSwipePtrDownListener, true);
            if (window.__ytSwipePtrMoveListener) document.removeEventListener('pointermove', window.__ytSwipePtrMoveListener, true);
            if (window.__ytSwipePtrUpListener) document.removeEventListener('pointerup', window.__ytSwipePtrUpListener, true);
            if (window.__ytSwipePtrCancelListener) document.removeEventListener('pointercancel', window.__ytSwipePtrCancelListener, true);
            if (window.__ytSwipeTouchMoveListener) document.removeEventListener('touchmove', window.__ytSwipeTouchMoveListener, true);

            window.__ytSwipePtrDownListener = onStagePtrDown;
            window.__ytSwipePtrMoveListener = onStagePtrMove;
            window.__ytSwipePtrUpListener = onStagePtrEnd;
            window.__ytSwipePtrCancelListener = onStagePtrEnd;
            window.__ytSwipeTouchMoveListener = onStageTouchMove;

            document.addEventListener('pointerdown', onStagePtrDown, { capture: true, passive: true });
            document.addEventListener('pointermove', onStagePtrMove, { capture: true, passive: false });
            document.addEventListener('pointerup', onStagePtrEnd, { capture: true, passive: true });
            document.addEventListener('pointercancel', onStagePtrEnd, { capture: true, passive: true });
            document.addEventListener('touchmove', onStageTouchMove, { capture: true, passive: false });

            if (window.__ytWheelEaseCleanup) {
                try { window.__ytWheelEaseCleanup(); } catch (_) {}
                window.__ytWheelEaseCleanup = null;
            }
            let lastWheelAt = 0;
            let wheelRaf = 0;
            let wheelScrollEl = null;
            let wheelTargetTop = 0;
            let wheelLastSetTop = 0;
            let wheelManualCleanup = null;
            const stopWheelEase = () => {
                if (wheelRaf) {
                    cancelAnimationFrame(wheelRaf);
                    wheelRaf = 0;
                }
                if (wheelManualCleanup) {
                    try { wheelManualCleanup(); } catch (_) {}
                    wheelManualCleanup = null;
                }
                wheelScrollEl = null;
            };
            window.__ytWheelEaseCleanup = stopWheelEase;
            const onHostWheel = (e) => {
                const host = document.getElementById('yt-player-host');
                if (!host || !host.classList.contains('mode-docked')) return;
                const appShell = document.querySelector('.app-shell');
                if (appShell && appShell.classList.contains('native-fullscreen')) return;
                if (!host.contains(e.target)) return;

                const dy = e.deltaMode === 1 ? e.deltaY * 32 : (e.deltaMode === 2 ? e.deltaY * window.innerHeight : e.deltaY);
                const shortsSlot = document.getElementById('yt-shorts-player-slot');
                if (shortsSlot) {
                    stopWheelEase();
                    e.preventDefault();
                    if (Math.abs(dy) < 15) return;
                    const now = Date.now();
                    if (now - lastWheelAt < 350) return;
                    lastWheelAt = now;
                    dioxus.send({ action: dy > 0 ? 'down' : 'up' });
                    return;
                }
                const watchSlot = document.getElementById('yt-watch-player-slot');
                if (watchSlot) {
                    const scrollEl = document.getElementById('yt-main-scroll') || document.querySelector('.main-scroll');
                    if (scrollEl && dy !== 0) {
                        e.preventDefault();
                        const maxTop = Math.max(0, scrollEl.scrollHeight - scrollEl.clientHeight);
                        if (Math.abs(dy) < 40) {
                            stopWheelEase();
                            scrollEl.scrollTop = Math.max(0, Math.min(maxTop, scrollEl.scrollTop + dy));
                            return;
                        }
                        if (wheelScrollEl !== scrollEl) {
                            stopWheelEase();
                            wheelScrollEl = scrollEl;
                            wheelTargetTop = scrollEl.scrollTop;
                            wheelLastSetTop = wheelTargetTop;
                            const onManualScroll = () => {
                                if (wheelRaf && wheelScrollEl && Math.abs(wheelScrollEl.scrollTop - wheelLastSetTop) > 3) {
                                    stopWheelEase();
                                }
                            };
                            const onManualWheelOutside = (ev) => {
                                if (!host.contains(ev.target)) {
                                    stopWheelEase();
                                }
                            };
                            scrollEl.addEventListener('scroll', onManualScroll, { passive: true });
                            scrollEl.addEventListener('pointerdown', stopWheelEase, { passive: true });
                            document.addEventListener('wheel', onManualWheelOutside, { passive: true });
                            wheelManualCleanup = () => {
                                scrollEl.removeEventListener('scroll', onManualScroll);
                                scrollEl.removeEventListener('pointerdown', stopWheelEase);
                                document.removeEventListener('wheel', onManualWheelOutside);
                            };
                        }
                        wheelTargetTop = Math.max(0, Math.min(maxTop, wheelTargetTop + dy));
                        if (!wheelRaf) {
                            const tick = () => {
                                if (!wheelScrollEl) {
                                    wheelRaf = 0;
                                    return;
                                }
                                const maxT = Math.max(0, wheelScrollEl.scrollHeight - wheelScrollEl.clientHeight);
                                wheelTargetTop = Math.max(0, Math.min(maxT, wheelTargetTop));
                                const cur = wheelScrollEl.scrollTop;
                                const diff = wheelTargetTop - cur;
                                if (Math.abs(diff) < 0.8 || (cur <= 0 && diff < 0) || (cur >= maxT && diff > 0)) {
                                    wheelLastSetTop = wheelTargetTop;
                                    wheelScrollEl.scrollTop = wheelTargetTop;
                                    stopWheelEase();
                                    return;
                                }
                                const nextTop = cur + diff * 0.28;
                                wheelLastSetTop = nextTop;
                                wheelScrollEl.scrollTop = nextTop;
                                wheelRaf = requestAnimationFrame(tick);
                            };
                            wheelRaf = requestAnimationFrame(tick);
                        }
                    }
                }
            };
            if (window.__ytWheelListener) document.removeEventListener('wheel', window.__ytWheelListener);
            window.__ytWheelListener = onHostWheel;
            document.addEventListener('wheel', onHostWheel, { passive: false });

            if (window.__ytKeyListener) {
                window.removeEventListener('keydown', window.__ytKeyListener);
            }
            const onKeyDown = (e) => {
                if (e.altKey && !e.ctrlKey && !e.metaKey) {
                    if (e.key === 'ArrowLeft') {
                        e.preventDefault();
                        if (!e.repeat) dioxus.send({ action: 'nav_back' });
                        return;
                    }
                    if (e.key === 'ArrowRight') {
                        e.preventDefault();
                        if (!e.repeat) dioxus.send({ action: 'nav_forward' });
                        return;
                    }
                }
                const ae = document.activeElement;
                const isTextInput = !!ae && (
                    ae.tagName === 'TEXTAREA'
                    || ae.isContentEditable
                    || (ae.tagName === 'INPUT' && !['range', 'checkbox', 'radio', 'button'].includes((ae.type || '').toLowerCase()))
                );
                if (e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && !isTextInput) {
                    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
                        const host = document.getElementById('yt-player-host');
                        const active = host && !host.classList.contains('mode-hidden');
                        if (active) {
                            e.preventDefault();
                            if (!e.repeat) {
                                dioxus.send({ action: e.key === 'ArrowLeft' ? 'chapter_prev' : 'chapter_next' });
                            }
                            return;
                        }
                    }
                }
                if (e.ctrlKey || e.metaKey || e.altKey) return;
                if (isTextInput) {
                    if (e.key === 'Escape') {
                        ae.blur();
                    } else {
                        return;
                    }
                }
                if (e.key === '/' && !e.shiftKey) {
                    const search = document.getElementById('yt-global-search');
                    if (search) {
                        e.preventDefault();
                        search.focus();
                        if (search.select) search.select();
                    }
                    return;
                }
                if (e.key === 'Escape') {
                    if (e.repeat) return;
                    const hasOverlay = !!document.querySelector('.popover-menu, .dropdown-panel, .card-menu-pop, .shorts-comments-drawer, .player-settings-pop, .modal-backdrop, .queue-backdrop');
                    dioxus.send({ action: hasOverlay ? 'escape_overlay' : 'escape' });
                    return;
                }
                if (e.key === '?' || (e.shiftKey && e.key === '/')) {
                    e.preventDefault();
                    if (!e.repeat) dioxus.send({ action: 'toggle_shortcuts' });
                    return;
                }
                if (!e.shiftKey && e.key === 'F11') {
                    e.preventDefault();
                    if (!e.repeat) dioxus.send({ action: 'fullscreen' });
                    return;
                }

                const host = document.getElementById('yt-player-host');
                const active = host && !host.classList.contains('mode-hidden');
                if (!active) return;

                const isShorts = document.getElementById('yt-shorts-player-slot') !== null;

                if (e.key === ' ' || e.code === 'Space' || (!e.shiftKey && (e.key === 'k' || e.key === 'K'))) {
                    e.preventDefault();
                    if (!e.repeat) dioxus.send({ action: 'play_pause' });
                } else if (!e.shiftKey && (e.key === 'j' || e.key === 'J')) {
                    e.preventDefault();
                    dioxus.send({ action: 'seek_rel', delta: -10.0 });
                } else if (!e.shiftKey && (e.key === 'l' || e.key === 'L')) {
                    e.preventDefault();
                    dioxus.send({ action: 'seek_rel', delta: 10.0 });
                } else if (e.key === 'ArrowLeft') {
                    e.preventDefault();
                    dioxus.send({ action: 'seek_rel', delta: -5.0 });
                } else if (e.key === 'ArrowRight') {
                    e.preventDefault();
                    dioxus.send({ action: 'seek_rel', delta: 5.0 });
                } else if (e.key === 'ArrowUp') {
                    e.preventDefault();
                    if (!isShorts || !e.repeat) dioxus.send({ action: 'up' });
                } else if (e.key === 'ArrowDown') {
                    e.preventDefault();
                    if (!isShorts || !e.repeat) dioxus.send({ action: 'down' });
                } else if (!e.shiftKey && (e.key === 'm' || e.key === 'M')) {
                    e.preventDefault();
                    if (!e.repeat) dioxus.send({ action: 'mute' });
                } else if (!e.shiftKey && (e.key === 'f' || e.key === 'F')) {
                    e.preventDefault();
                    if (!e.repeat) dioxus.send({ action: 'fullscreen' });
                } else if (!e.shiftKey && (e.key === 't' || e.key === 'T')) {
                    e.preventDefault();
                    if (!e.repeat) dioxus.send({ action: 'theater' });
                } else if (!e.shiftKey && (e.key === 'i' || e.key === 'I')) {
                    e.preventDefault();
                    if (!e.repeat) dioxus.send({ action: 'mini' });
                } else if (!e.shiftKey && (e.key === 'c' || e.key === 'C')) {
                    e.preventDefault();
                    if (!e.repeat) dioxus.send({ action: 'captions' });
                } else if (!e.shiftKey && e.key >= '0' && e.key <= '9') {
                    e.preventDefault();
                    if (!e.repeat) dioxus.send({ action: 'pct_seek', digit: Number(e.key) });
                } else if (!e.shiftKey && e.key === ',') {
                    e.preventDefault();
                    dioxus.send({ action: 'frame_step', delta: -1.0 / 30.0 });
                } else if (!e.shiftKey && e.key === '.') {
                    e.preventDefault();
                    dioxus.send({ action: 'frame_step', delta: 1.0 / 30.0 });
                } else if (!e.shiftKey && e.key === 'Home') {
                    e.preventDefault();
                    if (!e.repeat) dioxus.send({ action: 'seek_edge', end: false });
                } else if (!e.shiftKey && e.key === 'End') {
                    e.preventDefault();
                    if (!e.repeat) dioxus.send({ action: 'seek_edge', end: true });
                } else if (e.key === '<' || (e.shiftKey && e.key === ',')) {
                    e.preventDefault();
                    dioxus.send({ action: 'speed_down' });
                } else if (e.key === '>' || (e.shiftKey && e.key === '.')) {
                    e.preventDefault();
                    dioxus.send({ action: 'speed_up' });
                } else if (e.shiftKey && (e.key === 'N' || e.key === 'n')) {
                    e.preventDefault();
                    if (!e.repeat) dioxus.send({ action: 'next' });
                } else if (e.shiftKey && (e.key === 'P' || e.key === 'p')) {
                    e.preventDefault();
                    if (!e.repeat) dioxus.send({ action: 'prev' });
                }
            };
            window.__ytKeyListener = onKeyDown;
            window.addEventListener('keydown', onKeyDown);
            if (window.__ytMouseNavListener) {
                window.removeEventListener('mouseup', window.__ytMouseNavListener);
            }
            const onMouseNav = (e) => {
                if (e.button === 3) {
                    e.preventDefault();
                    dioxus.send({ action: 'nav_back' });
                } else if (e.button === 4) {
                    e.preventDefault();
                    dioxus.send({ action: 'nav_forward' });
                }
            };
            window.__ytMouseNavListener = onMouseNav;
            window.addEventListener('mouseup', onMouseNav);
            await new Promise(() => {});
        "#;

        let mut net_rx = ctx_hook.network_gen.subscribe();
        let proxy_net = ctx_hook.proxy.clone();
        spawn(async move {
            while net_rx.changed().await.is_ok() {
                let online_state = player
                    .active
                    .peek()
                    .as_ref()
                    .filter(|a| a.offline_playback.is_none())
                    .map(|a| (!a.loading, a.error.is_some(), active_is_live(a)));
                let Some((is_ready, active_has_err, is_live_now)) = online_state else {
                    continue;
                };
                if !is_ready {
                    continue;
                }
                let has_err = playback_error.peek().is_some() || active_has_err;
                let is_buf = *buffering.peek();
                if (has_err || is_buf) && !*fallback_in_flight.peek() {
                    if last_net_reload_at
                        .peek()
                        .is_some_and(|t| t.elapsed() < Duration::from_secs(4))
                    {
                        pending_net_refresh.set(true);
                        continue;
                    }
                    pending_net_refresh.set(false);
                    last_net_reload_at.set(Some(Instant::now()));
                    proxy_net.clear_remote_entries();
                    let resume_t = *player.current_time.peek();
                    if !is_live_now && resume_t > 1.0 {
                        player.initial_seek.set(Some(resume_t));
                    }
                    player.reload_current();
                } else {
                    pending_net_refresh.set(true);
                }
            }
        });

        spawn(async move {
            #[cfg(not(target_os = "android"))]
            let script = {
                let mut s = String::from(
                    r#"if ('mediaSession' in navigator) {
                        try {
                            navigator.mediaSession.setActionHandler('play', () => {
                                window.__ytResumePlayback ? window.__ytResumePlayback() : (() => {
                                    const v = document.getElementById('yt-video');
                                    if (v && v.paused) v.play().catch(() => {});
                                })();
                            });
                            navigator.mediaSession.setActionHandler('pause', () => {
                                window.__ytUserPause ? window.__ytUserPause() : (() => {
                                    const v = document.getElementById('yt-video');
                                    if (v && !v.paused) v.pause();
                                })();
                            });
                            navigator.mediaSession.setActionHandler('previoustrack', () => dioxus.send({ action: 'prev' }));
                            navigator.mediaSession.setActionHandler('nexttrack', () => dioxus.send({ action: 'next' }));
                            navigator.mediaSession.setActionHandler('seekbackward', (d) => {
                                const off = (d && d.seekOffset) ? d.seekOffset : 10;
                                dioxus.send({ action: 'seek_rel', delta: -off });
                            });
                            navigator.mediaSession.setActionHandler('seekforward', (d) => {
                                const off = (d && d.seekOffset) ? d.seekOffset : 10;
                                dioxus.send({ action: 'seek_rel', delta: off });
                            });
                            navigator.mediaSession.setActionHandler('seekto', (d) => {
                                if (d && isFinite(d.seekTime) && window.__ytSeek) window.__ytSeek(d.seekTime);
                            });
                        } catch (_) {}
                    }
"#,
                );
                s.push_str(script);
                s
            };
            #[cfg(target_os = "android")]
            let script = script.to_string();
            let mut eval = document::eval(&script);
            while let Ok(ev) = eval.recv::<serde_json::Value>().await {
                handle_shortcut_event(
                    &ev,
                    &ctx_hook,
                    nav,
                    auth,
                    player,
                    selected_speed,
                    selected_caption,
                    last_caption,
                    caption_urls,
                    show_player_settings,
                    volume,
                    sb_muted_active,
                    controls_visible,
                    cursor_hidden,
                    scrub_frac,
                    hover_frac,
                    last_stage_swipe_at,
                    last_stage_tap,
                    click_seq,
                    osd_seq,
                    osd_text,
                    upnext_seq,
                    upnext_countdown,
                );
            }
        });
    });

    // Sync window title and MediaSession metadata
    use_effect(move || {
        let active_snap = player.active.read().clone();
        #[cfg(not(target_os = "android"))]
        let is_playing = (player.playing)();
        if let Some(a) = active_snap {
            let title = if a.video.title.is_empty() {
                a.video.id.clone()
            } else {
                a.video.title.clone()
            };
            set_window_title(&format!("{title} - YouTube"));
            #[cfg(not(target_os = "android"))]
            {
                let artist = a.video.channel_name.clone();
                let art = if a.video.thumbnail.is_empty() {
                    default_thumb(&a.video.id)
                } else {
                    a.video.thumbnail.clone()
                };
                let t_json = serde_json::to_string(&title).unwrap_or_else(|_| "\"\"".into());
                let a_json = serde_json::to_string(&artist).unwrap_or_else(|_| "\"\"".into());
                let p_json = serde_json::to_string(&art).unwrap_or_else(|_| "\"\"".into());
                let state_str = if is_playing { "playing" } else { "paused" };
                let _ = document::eval(&format!(
                    "if ('mediaSession' in navigator) {{ try {{ navigator.mediaSession.metadata = new MediaMetadata({{ title: {t_json}, artist: {a_json}, artwork: [{{ src: {p_json} }}] }}); navigator.mediaSession.playbackState = '{state_str}'; }} catch (_) {{}} }}"
                ));
            }
        } else {
            set_window_title("YouTubeRust");
            #[cfg(not(target_os = "android"))]
            let _ = document::eval(
                "if ('mediaSession' in navigator) { try { navigator.mediaSession.metadata = null; navigator.mediaSession.playbackState = 'none'; } catch (_) {} }",
            );
        }
    });

    #[cfg(target_os = "android")]
    use_effect(move || {
        let active_snap = player.active.read().clone();
        let is_playing = (player.playing)();
        let is_buffering = buffering();
        let has_upnext = upnext_countdown.read().is_some();
        let is_fallback = fallback_in_flight();
        let is_audio_only = (player.audio_only)();
        let speed = selected_speed();
        let pos_ms = (*player.current_time.peek() * 1000.0).max(0.0) as i64;
        if let Some(a) = active_snap {
            let is_live = active_is_live(&a);
            let eff_speed = if is_live { 1.0 } else { speed };
            let speed_tenths = (eff_speed * 10.0).round() as i32;
            let dur = if is_live { 0.0 } else { (player.duration)() };
            let title = if a.video.title.is_empty() {
                a.video.id.clone()
            } else {
                a.video.title.clone()
            };
            let author = a.video.channel_name.clone();
            let thumb = if a.video.thumbnail.is_empty() {
                default_thumb(&a.video.id)
            } else {
                a.video.thumbnail.clone()
            };
            let dur_ms = if is_live {
                0
            } else {
                ((dur * 1000.0).max(0.0) as i64 / 1000) * 1000
            };
            let keep_alive =
                is_playing || a.loading || is_buffering || has_upnext || is_fallback;
            let key = (
                true,
                a.video.id.clone(),
                title.clone(),
                author.clone(),
                thumb.clone(),
                is_playing,
                keep_alive,
                is_audio_only,
                dur_ms,
                speed_tenths,
            );
            if *last_android_svc_key.peek() != Some(key.clone()) {
                last_android_svc_key.set(Some(key));
                crate::android::update_playback_service(
                    true,
                    is_playing,
                    keep_alive,
                    is_audio_only,
                    &title,
                    &author,
                    &thumb,
                    dur_ms,
                    pos_ms,
                    eff_speed as f32,
                );
            }
        } else {
            let key = (
                false,
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                false,
                false,
                false,
                0,
                10,
            );
            if *last_android_svc_key.peek() != Some(key.clone()) {
                last_android_svc_key.set(Some(key));
                crate::android::update_playback_service(
                    false, false, false, false, "", "", "", 0, 0, 1.0,
                );
            }
        }
    });

    #[cfg(target_os = "android")]
    use_hook(move || {
        let mut pip_rx = crate::android::take_pip_receiver();
        spawn(async move {
            while let Some(is_pip) = pip_rx.recv().await {
                if *player.pip_window.peek() != is_pip {
                    player.pip_window.set(is_pip);
                }
            }
        });

        let mut bg_rx = crate::android::take_background_receiver();
        spawn(async move {
            while let Some(bg) = bg_rx.recv().await {
                let _ = document::eval(&format!(
                    "window.__ytSetAndroidBg && window.__ytSetAndroidBg({bg});"
                ));
            }
        });

        let mut media_rx = crate::android::take_media_action_receiver();
        spawn(async move {
            while let Some(action) = media_rx.recv().await {
                match action.as_str() {
                    "play" => {
                        let _ = document::eval(
                            "window.__ytResumePlayback ? window.__ytResumePlayback() : (() => { const v = document.getElementById('yt-video'); if (v && (v.paused || v.ended)) { v.play().catch(() => {}); if (window.__ytAudio) window.__ytAudio.play().catch(() => {}); } })();",
                        );
                    }
                    "pause" => {
                        let _ = document::eval(
                            "window.__ytUserPause ? window.__ytUserPause() : (window.__ytPause && window.__ytPause());",
                        );
                    }
                    "toggle" => {
                        let _ = document::eval("window.__ytPlayPause && window.__ytPlayPause();");
                    }
                    "focus_pause" => {
                        let _ = document::eval("window.__ytFocusPause && window.__ytFocusPause();");
                    }
                    "focus_resume" => {
                        let _ =
                            document::eval("window.__ytFocusResume && window.__ytFocusResume();");
                    }
                    "duck_start" => {
                        let _ = document::eval("window.__ytSetDuck && window.__ytSetDuck(true);");
                    }
                    "duck_end" => {
                        let _ = document::eval("window.__ytSetDuck && window.__ytSetDuck(false);");
                    }
                    s if s.starts_with("seek:") => {
                        if let Ok(ms) = s[5..].parse::<i64>()
                            && ms >= 0
                        {
                            let next_up = *upnext_seq.peek() + 1;
                            upnext_seq.set(next_up);
                            upnext_countdown.set(None);
                            player.request_seek(ms as f64 / 1000.0);
                        }
                    }
                    "next" => {
                        if matches!(nav.current(), Route::Shorts { .. }) {
                            player.request_shorts_step(1);
                        } else {
                            let next_up = *upnext_seq.peek() + 1;
                            upnext_seq.set(next_up);
                            upnext_countdown.set(None);
                            let was_mini = *player.force_mini.peek();
                            let hide_shorts = nav.settings.peek().hide_shorts;
                            if let Some(next) = player.advance_next(true, hide_shorts)
                                && matches!(nav.current(), Route::Watch { .. })
                            {
                                if was_mini {
                                    player.force_mini.set(true);
                                    player.keep_mini_once.set(true);
                                }
                                let next_pl = player
                                    .active
                                    .peek()
                                    .as_ref()
                                    .and_then(|a| a.playlist_id.clone());
                                nav.navigate(Route::Watch {
                                    video_id: next.id,
                                    playlist_id: next_pl,
                                    start_secs: None,
                                });
                            }
                        }
                    }
                    "prev" => {
                        if matches!(nav.current(), Route::Shorts { .. }) {
                            player.request_shorts_step(-1);
                        } else {
                            let next_up = *upnext_seq.peek() + 1;
                            upnext_seq.set(next_up);
                            upnext_countdown.set(None);
                            let was_mini = *player.force_mini.peek();
                            if let Some(prev) = player.step_prev()
                                && matches!(nav.current(), Route::Watch { .. })
                            {
                                if was_mini {
                                    player.force_mini.set(true);
                                    player.keep_mini_once.set(true);
                                }
                                let prev_pl = player
                                    .active
                                    .peek()
                                    .as_ref()
                                    .and_then(|a| a.playlist_id.clone());
                                nav.navigate(Route::Watch {
                                    video_id: prev.id,
                                    playlist_id: prev_pl,
                                    start_secs: None,
                                });
                            }
                        }
                    }
                    "stop" => {
                        let _ = document::eval(
                            "window.__ytUserPause ? window.__ytUserPause() : (window.__ytPause && window.__ytPause());",
                        );
                        player.close();
                    }
                    _ => {}
                }
            }
        });
    });

    use_effect(move || {
        let cur_ver = (auth.version)();
        if *wt_auth_ver.peek() != cur_ver {
            wt_auth_ver.set(cur_ver);
            if let Some(prev_tx) = wt_tx.write().take() {
                let _ = prev_tx.send(WatchtimeEvent::Abort);
            }
        }
    });

    // 1. Progressive Parallel Media Loader
    let ctx_loader = ctx.clone();
    use_effect(move || {
        let epoch = (player.load_epoch)();
        let tick = (player.reload_tick)();
        let is_new_epoch = *prev_epoch.peek() != epoch;
        let is_reload = *prev_tick.peek() != tick && tick > 0;
        prev_epoch.set(epoch);
        prev_tick.set(tick);

        let active_opt = player.active.peek().clone();
        let Some(media) = active_opt else {
            if let Some(prev_tx) = wt_tx.write().take() {
                let last_t = *player.current_time.peek();
                let _ = prev_tx.send(WatchtimeEvent::Finish { secs: last_t });
            }
            reset_js_player();
            ctx_loader.proxy.clear_remote_entries();
            if *player.is_fullscreen.peek() {
                player.is_fullscreen.set(false);
                set_native_fullscreen(false);
            }
            if *player.pip_window.peek() {
                player.pip_window.set(false);
                let st_w = ctx_loader.store.settings_snapshot();
                set_pip_window(false, Some((st_w.window_width, st_w.window_height)));
            }
            show_player_settings.set(false);
            sb_submit_open.set(false);
            sb_mark_start.set(None);
            sb_mark_end.set(None);
            sb_submit_msg.set(None);
            sb_fetched_key.set(None);
            sb_muted_active.set(false);
            playback_stats.set(None);
            actual_video_res.set((0, 0));
            caption_urls.set(Vec::new());
            last_caption.set(None);
            translate_lang.set(String::new());
            let next_up = *upnext_seq.peek() + 1;
            upnext_seq.set(next_up);
            upnext_countdown.set(None);
            storyboard_sheets.set(Vec::new());
            storyboard_registered.set(false);
            quality_options.set(Vec::new());
            audio_options.set(Vec::new());
            heatmap_path.set(None);
            offline_target.set(None);
            sb_toast.set(None);
            playback_error.set(None);
            hover_frac.set(None);
            scrub_frac.set(None);
            buffered_secs.set(0.0);
            buffering.set(false);
            controls_visible.set(true);
            cursor_hidden.set(false);
            failed_sources.set(Vec::new());
            same_source_refreshed.set(false);
            force_skip_hls.set(false);
            fallback_codec_override.set(None);
            pending_net_refresh.set(false);
            playing_since.set(None);
            fallback_in_flight.set(false);
            fallback_gen.set(0);
            loaded_key.set((0, 0, 0));
            last_engine_loaded.set((0, 0, 0));
            return;
        };

        if is_new_epoch {
            if let Some(prev_tx) = wt_tx.write().take() {
                let last_t = *player.current_time.peek();
                let _ = prev_tx.send(WatchtimeEvent::Finish { secs: last_t });
            }
            reset_js_player();
            show_player_settings.set(false);
            sb_submit_open.set(false);
            sb_mark_start.set(None);
            sb_mark_end.set(None);
            sb_submit_msg.set(None);
            sb_fetched_key.set(None);
            sb_muted_active.set(false);
            playback_stats.set(None);
            actual_video_res.set((0, 0));
            player.playing.set(false);
            caption_urls.set(Vec::new());
            last_caption.set(None);
            translate_lang.set(String::new());
            let next_up = *upnext_seq.peek() + 1;
            upnext_seq.set(next_up);
            upnext_countdown.set(None);
            storyboard_sheets.set(Vec::new());
            storyboard_registered.set(false);
            quality_options.set(Vec::new());
            audio_options.set(Vec::new());
            heatmap_path.set(None);
            offline_target.set(None);
            sb_toast.set(None);
            hover_frac.set(None);
            scrub_frac.set(None);
            buffered_secs.set(0.0);
            buffering.set(false);
            controls_visible.set(true);
            cursor_hidden.set(false);
            failed_sources.set(Vec::new());
            same_source_refreshed.set(false);
            force_skip_hls.set(false);
            fallback_codec_override.set(None);
            pending_net_refresh.set(false);
            playing_since.set(None);
            fallback_in_flight.set(false);
            fallback_gen.set(0);
            loaded_key.set((0, 0, 0));
            last_engine_loaded.set((0, 0, 0));
        }
        if is_reload {
            reset_js_player();
            sb_muted_active.set(false);
            ctx_loader.proxy.clear_remote_entries();
            failed_sources.set(Vec::new());
            same_source_refreshed.set(false);
            force_skip_hls.set(false);
            fallback_codec_override.set(None);
            pending_net_refresh.set(false);
            playing_since.set(None);
            fallback_in_flight.set(false);
            fallback_gen.set(0);
        }
        playback_error.set(None);

        let st = (*ctx_loader.store.settings_snapshot()).clone();

        if let Some((path, is_hls_bundle)) = media.offline_playback.clone() {
            let url = if is_hls_bundle {
                ctx_loader.proxy.register_offline_hls(PathBuf::from(&path))
            } else {
                let mime = infer_offline_mime(&path);
                ctx_loader
                    .proxy
                    .register_local_file(PathBuf::from(&path), mime)
            };
            let caps: Vec<CaptionEntry> = if let Some((sub_path, sub_lang)) =
                media.offline_subtitle.clone()
                && !sub_path.is_empty()
                && Path::new(&sub_path).is_file()
            {
                let sub_url = ctx_loader
                    .proxy
                    .register_local_file(PathBuf::from(&sub_path), "text/vtt; charset=utf-8");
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
            caption_urls.set(caps.clone());
            let resume_secs = resume_position(
                media.video.is_short,
                media.video.is_live,
                st.resume_playback,
                ctx_loader.store.get_playback_progress(&media.video.id),
                media.video.watched_percent,
                media.video.duration_secs,
            );
            if media.loading
                && let Some(a) = player.active.write().as_mut()
            {
                a.loading = false;
                a.error = None;
            }
            if is_new_epoch {
                let session_spd = (*player.playback_rate.peek()).clamp(0.25, 3.0);
                if (*selected_speed.peek() - session_spd).abs() > 0.005 {
                    selected_speed.set(session_spd);
                }
                let init_cap = if st.captions_enabled && !caps.is_empty() {
                    Some(0)
                } else {
                    None
                };
                selected_caption.set(init_cap);
                last_caption.set(init_cap);
                selected_audio.set(None);
            }
            offline_target.set(Some(OfflineTarget {
                url,
                is_hls: is_hls_bundle,
                resume_secs,
            }));
            loaded_key.set((epoch, tick, 0));
            return;
        }

        let vid = media.video.id.clone();
        let pl = media.playlist_id.clone();
        if is_reload && tick > 0 {
            #[cfg(target_os = "android")]
            let sys_proxy = Some(crate::android::default_system_proxy());
            #[cfg(not(target_os = "android"))]
            let sys_proxy = None;
            ctx_loader.reset_network_state(sys_proxy);
        }

        // Task A: Stream resolution (starts playback immediately on completion)
        {
            let yt = ctx_loader.yt.clone();
            let store = ctx_loader.store.clone();
            let proxy = ctx_loader.proxy.clone();
            let rt = ctx_loader.rt.clone();
            let net_gen_tx = ctx_loader.network_gen.clone();
            let start_net_gen = *net_gen_tx.borrow();
            let st_s = st.clone();
            let vid_s = vid.clone();
            let mut auth = auth;
            spawn(async move {
                let mut stream_res = yt.get_streams(&vid_s).await;
                let net_changed = *net_gen_tx.borrow() != start_net_gen;
                if stream_res.is_err()
                    && net_changed
                    && *player.load_epoch.peek() == epoch
                    && *player.reload_tick.peek() == tick
                {
                    yt.invalidate_stream(&vid_s);
                    stream_res = yt.get_streams(&vid_s).await;
                }
                if yt.take_auth_dirty() {
                    auth.refresh_from_client(&yt, &store);
                }
                if *player.load_epoch.peek() != epoch || *player.reload_tick.peek() != tick {
                    return;
                }

                match stream_res {
                    Ok(s) => {
                        if s.length_secs > 0 {
                            player.duration.set(s.length_secs as f64);
                        }

                        let mut caps = build_caption_entries(&proxy, &s);
                        let active_tlang = translate_lang.peek().clone();
                        if !active_tlang.is_empty() {
                            caps = rebuild_caption_urls(&proxy, &caps, &active_tlang);
                        }
                        let q_opts = compute_quality_options(&s);
                        let a_opts = compute_audio_options(&s);

                        caption_urls.set(caps.clone());
                        storyboard_sheets.set(Vec::new());
                        storyboard_registered.set(false);
                        quality_options.set(q_opts.clone());
                        audio_options.set(a_opts);

                        if is_new_epoch {
                            let best_q = if st_s.default_quality == 0 {
                                0
                            } else {
                                q_opts
                                    .iter()
                                    .copied()
                                    .find(|&h| h <= st_s.default_quality)
                                    .or_else(|| q_opts.last().copied())
                                    .unwrap_or(st_s.default_quality)
                            };
                            let init_audio = hls_audio_choice(
                                &s,
                                None,
                                st_s.original_audio,
                                &st_s.language,
                            );
                            let init_cap = if st_s.captions_enabled {
                                pick_preferred_caption(
                                    &caps,
                                    &st_s.captions_lang,
                                    &st_s.ui_language,
                                    &st_s.language,
                                )
                            } else {
                                None
                            };
                            selected_quality.set(best_q);
                            selected_audio.set(init_audio);
                            let session_spd = (*player.playback_rate.peek()).clamp(0.25, 3.0);
                            if (*selected_speed.peek() - session_spd).abs() > 0.005 {
                                selected_speed.set(session_spd);
                            }
                            selected_caption.set(init_cap);
                            last_caption.set(init_cap);
                        } else {
                            let cur_q = *selected_quality.peek();
                            if cur_q != 0 && !q_opts.is_empty() && !q_opts.contains(&cur_q) {
                                let fallback_q = q_opts
                                    .iter()
                                    .copied()
                                    .find(|&h| h <= cur_q)
                                    .or_else(|| q_opts.last().copied())
                                    .unwrap_or(cur_q);
                                selected_quality.set(fallback_q);
                            }
                        }

                        let (enriched_opt, hm_opt) = {
                            let mut guard = player.active.write();
                            if let Some(a) = guard.as_mut() {
                                let enriched = enrich_video_item(
                                    &a.video,
                                    &vid_s,
                                    a.watch.as_ref(),
                                    Some(&s),
                                );
                                let hm_dur = if s.length_secs > 0 {
                                    s.length_secs as f64
                                } else {
                                    enriched.duration_secs.unwrap_or(0) as f64
                                };
                                let hm = a
                                    .watch
                                    .as_ref()
                                    .and_then(|w| build_heatmap_path(&w.heatmap, hm_dur));
                                a.video = enriched.clone();
                                a.stream = Some(s.clone());
                                a.loading = false;
                                a.error = None;
                                (Some(enriched), hm)
                            } else {
                                (None, None)
                            }
                        };

                        if let Some(enriched) = enriched_opt {
                            let mut q_guard = player.queue.write();
                            if let Some(slot) = q_guard.iter_mut().find(|x| x.id == vid_s) {
                                *slot = enriched;
                            }
                        }
                        if hm_opt.is_some() {
                            heatmap_path.set(hm_opt);
                        }

                        let cur_auth_ver = *auth.version.peek();
                        if *wt_auth_ver.peek() != cur_auth_ver {
                            if let Some(prev_tx) = wt_tx.write().take() {
                                let _ = prev_tx.send(WatchtimeEvent::Abort);
                            }
                            wt_auth_ver.set(cur_auth_ver);
                        }
                        if wt_tx.peek().is_none() && yt.has_web_auth() {
                            let (tx, rx) = mpsc::unbounded_channel();
                            *wt_tx.write() = Some(tx);
                            wt_auth_ver.set(cur_auth_ver);
                            let wt_yt = yt.clone();
                            let wt_store = store.clone();
                            let wt_vid = vid_s.clone();
                            let wt_dur = s.length_secs as f64;
                            rt.spawn(run_watchtime_loop(wt_yt, wt_store, wt_vid, wt_dur, rx));
                        }

                        loaded_key.set((epoch, tick, 0));
                    }
                    Err(err) => {
                        if let Some(a) = player.active.write().as_mut() {
                            a.loading = false;
                            a.error = Some(err.to_string());
                        }
                    }
                }
            });
        }

        if is_valid_video_id(&vid) {
            // Task B: Watch next / chapters / heatmap / metadata
            {
                let yt = ctx_loader.yt.clone();
                let store = ctx_loader.store.clone();
                let vid_w = vid.clone();
                let pl_w = pl.clone();
                let mut auth = auth;
                spawn(async move {
                    let watch_res = yt.watch_next(&vid_w, pl_w.as_deref()).await;
                    if yt.take_auth_dirty() {
                        auth.refresh_from_client(&yt, &store);
                    }
                    if *player.load_epoch.peek() != epoch || *player.reload_tick.peek() != tick {
                        return;
                    }
                    if let Ok(w) = watch_res {
                        let watch_is_live = w.is_live;
                        let (enriched_opt, hm) = {
                            let mut guard = player.active.write();
                            if let Some(a) = guard.as_mut() {
                                let enriched = enrich_video_item(
                                    &a.video,
                                    &vid_w,
                                    Some(&w),
                                    a.stream.as_ref(),
                                );
                                let hm_dur = a
                                    .stream
                                    .as_ref()
                                    .map(|s| s.length_secs as f64)
                                    .filter(|d| *d > 0.0)
                                    .unwrap_or_else(|| enriched.duration_secs.unwrap_or(0) as f64);
                                let hm = build_heatmap_path(&w.heatmap, hm_dur);
                                a.video = enriched.clone();
                                a.watch = Some(w);
                                (Some(enriched), hm)
                            } else {
                                (None, None)
                            }
                        };
                        if watch_is_live {
                            let _ = document::eval(
                                "window.__ytIsLive = true; window.__ytSetSpeed && window.__ytSetSpeed(1.0);",
                            );
                        }
                        heatmap_path.set(hm);
                        if let Some(enriched) = enriched_opt {
                            let mut q_guard = player.queue.write();
                            if let Some(slot) = q_guard.iter_mut().find(|x| x.id == vid_w) {
                                *slot = enriched;
                            }
                        }
                    }
                });
            }

            // Task C: SponsorBlock
            if st.sponsorblock {
                let active_cats = active_sb_categories(&st);
                let fetch_key = (epoch, st.sponsorblock_server.clone(), active_cats.clone());
                sb_fetched_key.set(Some(fetch_key.clone()));
                if !active_cats.is_empty() {
                    let services = ctx_loader.services.clone();
                    let vid_sb = vid.clone();
                    let st_sb = st.clone();
                    spawn(async move {
                        let Ok(segs) = services
                            .sponsor_segments(&vid_sb, &st_sb.sponsorblock_server, &active_cats)
                            .await
                        else {
                            return;
                        };
                        if *player.load_epoch.peek() != epoch
                            || *player.reload_tick.peek() != tick
                            || sb_fetched_key.peek().as_ref() != Some(&fetch_key)
                        {
                            return;
                        }
                        if !segs.is_empty() {
                            if let Some(a) = player.active.write().as_mut() {
                                a.segments = segs.clone();
                            }
                            let cur_loaded = *loaded_key.peek();
                            if cur_loaded.0 == epoch && cur_loaded.1 == tick {
                                let active_segs = filter_active_sb(&segs, &st_sb);
                                let sb_json = serde_json::to_string(&active_segs)
                                    .unwrap_or_else(|_| "[]".into());
                                let _ = document::eval(&format!(
                                    "window.__ytUpdateSb && window.__ytUpdateSb({sb_json});"
                                ));
                            }
                        }
                    });
                }
            }

            // Task D: Return YouTube Dislike
            if st.ryd {
                let services = ctx_loader.services.clone();
                let vid_ryd = vid;
                spawn(async move {
                    let ryd_res = services.ryd_votes(&vid_ryd).await.ok();
                    if *player.load_epoch.peek() != epoch || *player.reload_tick.peek() != tick {
                        return;
                    }
                    if let Some(votes) = ryd_res
                        && let Some(a) = player.active.write().as_mut()
                    {
                        a.ryd = Some(votes);
                    }
                });
            }
        }
    });

    // Reactively update SponsorBlock segments when settings change
    let ctx_sb_live = ctx.clone();
    use_effect(move || {
        let st = nav.settings.read().clone();
        let epoch = (player.load_epoch)();
        let active_info = player.active.read().as_ref().map(|a| {
            (
                a.video.id.clone(),
                a.offline_playback.is_some(),
                a.segments.clone(),
            )
        });
        let Some((vid, is_offline, segs)) = active_info else {
            return;
        };
        if is_offline {
            let _ = document::eval("window.__ytUpdateSb && window.__ytUpdateSb([]);");
            return;
        }
        let active_sb = filter_active_sb(&segs, &st);
        let sb_json = serde_json::to_string(&active_sb).unwrap_or_else(|_| "[]".into());
        let _ = document::eval(&format!(
            "window.__ytUpdateSb && window.__ytUpdateSb({sb_json});"
        ));

        let active_cats = active_sb_categories(&st);
        let desired_key = (epoch, st.sponsorblock_server.clone(), active_cats.clone());
        if st.sponsorblock
            && is_valid_video_id(&vid)
            && !active_cats.is_empty()
            && sb_fetched_key.peek().as_ref() != Some(&desired_key)
        {
            sb_fetched_key.set(Some(desired_key.clone()));
            let services = ctx_sb_live.services.clone();
            spawn(async move {
                let Ok(fetched) = services
                    .sponsor_segments(&vid, &st.sponsorblock_server, &active_cats)
                    .await
                else {
                    return;
                };
                if *player.load_epoch.peek() != epoch
                    || sb_fetched_key.peek().as_ref() != Some(&desired_key)
                {
                    return;
                }
                if let Some(a) = player.active.write().as_mut()
                    && a.segments != fetched
                {
                    a.segments = fetched.clone();
                }
                let active_segs = filter_active_sb(&fetched, &st);
                let json = serde_json::to_string(&active_segs).unwrap_or_else(|_| "[]".into());
                let _ = document::eval(&format!(
                    "window.__ytUpdateSb && window.__ytUpdateSb({json});"
                ));
            });
        }
    });

    // 2. Docking & Mode Management
    use_effect(move || {
        let route = nav.current();
        let _epoch = (player.load_epoch)();
        let force_mini = (player.force_mini)();
        let _theater = (player.theater)();
        let _fs = (player.is_fullscreen)();
        let _pip = *player.pip_window.read();
        let _sidebar_collapsed = *nav.sidebar_collapsed.read();
        let active_present = player.active.read().is_some();
        hover_frac.set(None);

        let target_selector = if !active_present {
            None
        } else if matches!(route, Route::Watch { .. }) && !force_mini {
            Some("#yt-watch-player-slot")
        } else if matches!(route, Route::Shorts { .. }) {
            Some("#yt-shorts-player-slot")
        } else {
            None
        };
        if target_selector.is_none() && *player.is_fullscreen.peek() {
            let mut p = player;
            p.is_fullscreen.set(false);
            set_native_fullscreen(false);
        }
        sync_docking(target_selector);
    });

    // 3. Playback Engine
    let ctx_engine = ctx.clone();
    use_effect(move || {
        let (epoch, tick, fb_gen) = loaded_key();
        let q = selected_quality();
        let audio = selected_audio();
        let audio_only = (player.audio_only)();
        let _codec_pref = active_codec_pref();
        if epoch == 0 {
            return;
        }

        let is_track_switch = *last_engine_loaded.peek() == (epoch, tick, fb_gen);
        last_engine_loaded.set((epoch, tick, fb_gen));

        let Some(media) = player.active.peek().clone() else {
            return;
        };
        let st = nav.settings.peek().clone();
        let vid = media.video.id.clone();

        let (playback_url, audio_url, is_hls, resume_secs, sb_segments, stats_info) =
            if let Some(off) = offline_target.peek().clone() {
                let init_seek = player.initial_seek.write().take();
                (
                    off.url,
                    None::<String>,
                    off.is_hls,
                    init_seek.unwrap_or(off.resume_secs),
                    Vec::new(),
                    (
                        if off.is_hls { "Offline HLS" } else { "Offline File" }.to_string(),
                        "Local".to_string(),
                        "Local".to_string(),
                    ),
                )
            } else {
                let Some(ref stream) = media.stream else {
                    return;
                };
                let skip_hls = *force_skip_hls.peek();
                let codec_ovr = fallback_codec_override.peek().clone();
                let Some(target) = resolve_online_playback(
                    &ctx_engine.proxy,
                    stream,
                    q,
                    audio.as_deref(),
                    audio_only,
                    &st,
                    skip_hls,
                    codec_ovr.as_deref(),
                ) else {
                    playback_error.set(Some("No compatible playback stream available".into()));
                    return;
                };
                let init_seek = player.initial_seek.write().take();
                let dur_secs = if stream.length_secs > 0 {
                    Some(stream.length_secs)
                } else {
                    media.video.duration_secs
                };
                let resume = init_seek.unwrap_or_else(|| {
                    resume_position(
                        media.video.is_short,
                        active_is_live(&media),
                        st.resume_playback,
                        ctx_engine.store.get_playback_progress(&vid),
                        media.video.watched_percent,
                        dur_secs,
                    )
                });
                let mode_text = tr(&st.ui_language, target.mode_label);
                let res_text = match target.resolution_label.as_str() {
                    "Auto" => tr(&st.ui_language, "Auto").to_string(),
                    "Audio Only" => tr(&st.ui_language, "Audio Only").to_string(),
                    _ => target.resolution_label,
                };
                (
                    target.video_url,
                    target.audio_url,
                    target.is_hls,
                    resume,
                    media.segments.clone(),
                    (
                        format!("{mode_text} ({})", format_stream_source(stream.source)),
                        res_text,
                        target.codecs_label,
                    ),
                )
            };

        playback_stats.set(Some(stats_info));
        actual_video_res.set((0, 0));
        let seq = *engine_seq.peek() + 1;
        engine_seq.set(seq);
        playback_error.set(None);
        buffering.set(false);

        let active_segments = if media.offline_playback.is_none() {
            filter_active_sb(&sb_segments, &st)
        } else {
            Vec::new()
        };

        let sb_json = serde_json::to_string(&active_segments).unwrap_or_else(|_| "[]".into());
        let hls_js_url = ctx_engine.proxy.hls_js_url();
        let src_json = serde_json::to_string(&playback_url).unwrap_or_else(|_| "\"\"".into());
        let audio_src_json = match &audio_url {
            Some(au) => serde_json::to_string(au).unwrap_or_else(|_| "null".into()),
            None => "null".into(),
        };
        let hls_url_json = serde_json::to_string(&hls_js_url).unwrap_or_else(|_| "\"\"".into());
        let vid_json = serde_json::to_string(&vid).unwrap_or_else(|_| "\"\"".into());
        let is_live_media = active_is_live(&media);
        let speed = if is_live_media {
            1.0
        } else {
            *selected_speed.peek()
        };
        let vol = (*volume.peek() / 100.0).clamp(0.0, 1.0);
        let is_muted = *player.muted.peek();
        let cap_js = (*selected_caption.peek()).map(|i| i as i64).unwrap_or(-1);

        let script = build_playback_script(
            seq,
            &vid_json,
            &src_json,
            &audio_src_json,
            is_hls,
            is_live_media,
            is_track_switch,
            &hls_url_json,
            &sb_json,
            resume_secs,
            speed,
            vol,
            is_muted,
            cap_js,
        );

        let store = ctx_engine.store.clone();
        let yt = ctx_engine.yt.clone();
        let proxy = ctx_engine.proxy.clone();
        let services = ctx_engine.services.clone();
        let rt = ctx_engine.rt.clone();
        let sb_server = st.sponsorblock_server.clone();
        let is_online = media.offline_playback.is_none();
        let is_short_media = media.video.is_short || matches!(nav.current(), Route::Shorts { .. });
        let mut auth = auth;

        spawn(async move {
            let mut eval = document::eval(&script);
            while let Ok(val) = eval.recv::<serde_json::Value>().await {
                if *engine_seq.peek() != seq
                    || *player.load_epoch.peek() != epoch
                    || *player.reload_tick.peek() != tick
                {
                    break;
                }
                if val.get("seq").and_then(|v| v.as_u64()) != Some(seq) {
                    continue;
                }
                match val.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                    "state" => {
                        let t = val.get("time").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let dur = val.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let buf = val.get("buffered").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let is_playing = val
                            .get("playing")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let vol_pct = val
                            .get("volume")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(100.0)
                            .clamp(0.0, 100.0);
                        let is_muted_dom = val
                            .get("muted")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let sb_muted = val
                            .get("sb_muted")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let save_flag = val.get("save").and_then(|v| v.as_bool()).unwrap_or(false);
                        let explicit_save = val
                            .get("explicit_save")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let vw = val.get("vw").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                        let vh = val.get("vh").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                        if vw > 0 && vh > 0 && *actual_video_res.peek() != (vw, vh) {
                            actual_video_res.set((vw, vh));
                        }

                        if dur > 0.0 && (*player.duration.peek() - dur).abs() > 0.1 {
                            player.duration.set(dur);
                        }
                        if (*player.current_time.peek() - t).abs() > 0.01 || is_playing {
                            player.current_time.set(t);
                        }
                        if (*buffered_secs.peek() - buf).abs() > 0.2 {
                            buffered_secs.set(buf);
                        }
                        if *player.playing.peek() != is_playing {
                            player.playing.set(is_playing);
                        }
                        if is_playing {
                            let started_opt = *playing_since.peek();
                            if let Some(started) = started_opt {
                                if started.elapsed() >= Duration::from_secs(30) {
                                    if !failed_sources.peek().is_empty() {
                                        failed_sources.set(Vec::new());
                                    }
                                    if *same_source_refreshed.peek() {
                                        same_source_refreshed.set(false);
                                    }
                                    playing_since.set(Some(Instant::now()));
                                }
                            } else {
                                playing_since.set(Some(Instant::now()));
                            }
                        } else if playing_since.peek().is_some() {
                            playing_since.set(None);
                        }
                        if is_playing && upnext_countdown.peek().is_some() {
                            let s = *upnext_seq.peek() + 1;
                            upnext_seq.set(s);
                            upnext_countdown.set(None);
                        }
                        if *sb_muted_active.peek() != sb_muted {
                            sb_muted_active.set(sb_muted);
                        }
                        if !sb_muted {
                            if (*volume.peek() - vol_pct).abs() > 0.5 {
                                volume.set(vol_pct);
                            }
                            if *player.muted.peek() != is_muted_dom {
                                player.muted.set(is_muted_dom);
                            }
                        }
                        let (hist_on, resume_on) = {
                            let s = nav.settings.peek();
                            (s.history_enabled, s.resume_playback)
                        };
                        let live_now = is_live_media
                            || player.active.peek().as_ref().is_some_and(active_is_live);
                        if resume_on && (save_flag || explicit_save) && !is_short_media && !live_now {
                            let eff_dur = if dur > 0.0 { dur } else { *player.duration.peek() };
                            if eff_dur > 0.0 && t >= eff_dur * 0.95 {
                                store.clear_playback_progress(&vid);
                            } else if t > 1.0 || explicit_save {
                                store.save_playback_progress(&vid, t, eff_dur);
                            }
                        }
                        if hist_on && let Some(tx) = wt_tx.peek().as_ref() {
                            let _ = tx.send(WatchtimeEvent::Progress {
                                secs: t,
                                dur,
                                playing: is_playing,
                            });
                        }
                    }
                    "buffering" => {
                        let active = val.get("active").and_then(|v| v.as_bool()).unwrap_or(false);
                        if *buffering.peek() != active {
                            buffering.set(active);
                        }
                    }
                    "sb_skip" => {
                        let uuid = val
                            .get("uuid")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let cat = val
                            .get("category")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Segment")
                            .to_string();
                        let from = val.get("from").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        if !uuid.is_empty() {
                            sb_toast.set(Some((uuid.clone(), cat, from)));
                            let dismiss_uuid = uuid.clone();
                            spawn(async move {
                                tokio::time::sleep(Duration::from_secs(6)).await;
                                if sb_toast
                                    .peek()
                                    .as_ref()
                                    .is_some_and(|(u, _, _)| u == &dismiss_uuid)
                                {
                                    sb_toast.set(None);
                                }
                            });
                            if is_online {
                                let srv = services.clone();
                                let srv_url = sb_server.clone();
                                rt.spawn(async move {
                                    srv.sponsor_viewed(&srv_url, &uuid).await;
                                });
                            }
                        }
                    }
                    "ended" => {
                        buffering.set(false);
                        store.clear_playback_progress(&vid);
                        if yt.take_auth_dirty() {
                            auth.refresh_from_client(&yt, &store);
                        }
                        if *player.sleep_timer_end_of_video.peek() {
                            player.sleep_timer_end_of_video.set(false);
                            sleep_preset.set("off".into());
                            let lang = nav.settings.peek().ui_language.clone();
                            show_osd(osd_seq, osd_text, tr(&lang, "Sleep timer paused playback"));
                        } else if *player.loop_playback.peek() || *player.repeat_mode.peek() == 2 {
                            let _ = document::eval(
                                "window.__ytSkippedIds = new Set(); window.__ytUnmutedSbIds = new Set(); const v = document.getElementById('yt-video'); if (v) { v.currentTime = 0; if (window.__ytSafePlay) { window.__ytSafePlay(v, 3); } else { v.play().catch(() => {}); } } if (window.__ytAudio) { window.__ytAudio.currentTime = 0; if (window.__ytSafePlay) { window.__ytSafePlay(window.__ytAudio, 3); } else { window.__ytAudio.play().catch(() => {}); } }",
                            );
                        } else if matches!(nav.current(), Route::Shorts { .. }) {
                            if nav.settings.peek().shorts_autoadvance {
                                player.request_shorts_step(1);
                            }
                        } else {
                            let (auto_next, hide_shorts) = {
                                let s = nav.settings.peek();
                                (s.autoplay_next, s.hide_shorts)
                            };
                            if let Some((_, next_v, _)) = player.next_candidate(auto_next, hide_shorts) {
                                #[cfg(target_os = "android")]
                                let bg_now = crate::android::is_app_backgrounded();
                                #[cfg(not(target_os = "android"))]
                                let bg_now = false;
                                if bg_now {
                                    advance_upnext(player, nav, upnext_seq, upnext_countdown);
                                } else {
                                    let up_seq = *upnext_seq.peek() + 1;
                                    upnext_seq.set(up_seq);
                                    upnext_countdown.set(Some((up_seq, next_v, 5)));
                                    spawn(async move {
                                        for rem in (0u8..5).rev() {
                                            tokio::time::sleep(Duration::from_secs(1)).await;
                                            if *upnext_seq.peek() != up_seq
                                                || *player.load_epoch.peek() != epoch
                                                || *player.reload_tick.peek() != tick
                                            {
                                                return;
                                            }
                                            if rem > 0 {
                                                let next_v = upnext_countdown
                                                    .peek()
                                                    .as_ref()
                                                    .map(|(_, v, _)| v.clone());
                                                if let Some(v_clone) = next_v {
                                                    upnext_countdown
                                                        .set(Some((up_seq, v_clone, rem)));
                                                }
                                            } else {
                                                advance_upnext(
                                                    player,
                                                    nav,
                                                    upnext_seq,
                                                    upnext_countdown,
                                                );
                                            }
                                        }
                                    });
                                }
                            }
                        }
                    }
                    "error" => {
                        if *fallback_in_flight.peek() {
                            continue;
                        }
                        let msg = val
                            .get("message")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Playback failed")
                            .to_string();
                        let expired = val.get("expired").and_then(|v| v.as_bool()).unwrap_or(false);
                        let stalled = val.get("stalled").and_then(|v| v.as_bool()).unwrap_or(false);
                        let hls_unavailable = val
                            .get("hlsUnavailable")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let js_media_err = val
                            .get("mediaError")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let is_media_err = !expired && !stalled && (js_media_err || is_media_decode_error(&msg));
                        let net_refresh = *pending_net_refresh.peek();
                        let active_stream_info = if offline_target.peek().is_none() {
                            player.active.peek().as_ref().and_then(|a| {
                                let live = active_is_live(a);
                                a.stream
                                    .as_ref()
                                    .map(|s| (a.video.id.clone(), s.source, s.clone(), live))
                            })
                        } else {
                            None
                        };
                        if let Some((fb_vid, cur_source, cur_stream, is_live_now)) = active_stream_info {
                            let audio_only_now = *player.audio_only.peek();
                            if hls_unavailable && !*force_skip_hls.peek() {
                                force_skip_hls.set(true);
                                if stream_has_direct_formats(&cur_stream, audio_only_now) {
                                    let resume_t = *player.current_time.peek();
                                    if !is_live_now && resume_t > 1.0 {
                                        player.initial_seek.set(Some(resume_t));
                                    }
                                    proxy.clear_remote_entries();
                                    let mut caps = build_caption_entries(&proxy, &cur_stream);
                                    let active_tlang = translate_lang.peek().clone();
                                    if !active_tlang.is_empty() {
                                        caps = rebuild_caption_urls(&proxy, &caps, &active_tlang);
                                    }
                                    let cur_cap_opt = *selected_caption.peek();
                                    if let Some(cur_cap) = cur_cap_opt
                                        && cur_cap >= caps.len()
                                    {
                                        let st_s = (*nav.settings.peek()).clone();
                                        let next_cap = pick_preferred_caption(
                                            &caps,
                                            &st_s.captions_lang,
                                            &st_s.ui_language,
                                            &st_s.language,
                                        );
                                        selected_caption.set(next_cap);
                                        last_caption.set(next_cap);
                                    }
                                    caption_urls.set(caps);
                                    storyboard_sheets.set(Vec::new());
                                    storyboard_registered.set(false);
                                    let next_fb = *fallback_gen.peek() + 1;
                                    fallback_gen.set(next_fb);
                                    loaded_key.set((epoch, tick, next_fb));
                                    continue;
                                }
                            }
                            if is_media_err {
                                let current_is_h264 = playback_stats
                                    .peek()
                                    .as_ref()
                                    .is_some_and(|(_, _, codecs)| {
                                        let c = codecs.to_ascii_lowercase();
                                        c.contains("avc1") || c.contains("avc3") || c == "h264"
                                    });
                                if fallback_codec_override.peek().as_deref() != Some("h264")
                                    && !current_is_h264
                                    && stream_has_h264_option(&cur_stream, *force_skip_hls.peek())
                                {
                                    fallback_codec_override.set(Some("h264".to_string()));
                                    let resume_t = *player.current_time.peek();
                                    if !is_live_now && resume_t > 1.0 {
                                        player.initial_seek.set(Some(resume_t));
                                    }
                                    let next_fb = *fallback_gen.peek() + 1;
                                    fallback_gen.set(next_fb);
                                    loaded_key.set((epoch, tick, next_fb));
                                    continue;
                                }
                            }
                            let already_refreshed = *same_source_refreshed.peek();
                            let skip_same_source = hls_unavailable || is_media_err;
                            let do_same_source_refresh =
                                !skip_same_source && (net_refresh || !already_refreshed);
                            let can_fallback =
                                failed_sources.peek().len() < 8 || do_same_source_refresh;
                            if can_fallback {
                                let resume_t = *player.current_time.peek();
                                if !is_live_now && resume_t > 1.0 {
                                    player.initial_seek.set(Some(resume_t));
                                }
                                if hls_unavailable {
                                    force_skip_hls.set(true);
                                }
                                if is_media_err {
                                    fallback_codec_override.set(Some("h264".to_string()));
                                }
                                pending_net_refresh.set(false);
                                proxy.clear_remote_entries();
                                let mut excluded = if do_same_source_refresh {
                                    same_source_refreshed.set(true);
                                    failed_sources.peek().clone()
                                } else {
                                    let mut ex = failed_sources.peek().clone();
                                    if !ex.contains(&cur_source) {
                                        ex.push(cur_source);
                                    }
                                    failed_sources.set(ex.clone());
                                    ex
                                };
                                let skip_hls_now = *force_skip_hls.peek();
                                let start_track_gen = *track_switch_gen.peek();
                                fallback_in_flight.set(true);
                                buffering.set(true);
                                playback_error.set(None);
                                let yt_fb = yt.clone();
                                let proxy_fb = proxy.clone();
                                let st_s = (*nav.settings.peek()).clone();
                                let mut auth_fb = auth;
                                let store_fb = store.clone();
                                spawn(async move {
                                    let res = loop {
                                        yt_fb.invalidate_stream(&fb_vid);
                                        let attempt =
                                            yt_fb.get_streams_excluding(&fb_vid, &excluded).await;
                                        if *player.load_epoch.peek() != epoch
                                            || *player.reload_tick.peek() != tick
                                            || *track_switch_gen.peek() != start_track_gen
                                        {
                                            return;
                                        }
                                        match attempt {
                                            Ok(s)
                                                if skip_hls_now
                                                    && !stream_has_direct_formats(
                                                        &s,
                                                        audio_only_now,
                                                    ) =>
                                            {
                                                if !excluded.contains(&s.source)
                                                    && excluded.len() < 8
                                                {
                                                    excluded.push(s.source);
                                                    failed_sources.set(excluded.clone());
                                                } else {
                                                    break Ok(None);
                                                }
                                            }
                                            Ok(s) => break Ok(Some(s)),
                                            Err(err) => break Err(err),
                                        }
                                    };
                                    if yt_fb.take_auth_dirty() {
                                        auth_fb.refresh_from_client(&yt_fb, &store_fb);
                                    }
                                    if *player.load_epoch.peek() != epoch
                                        || *player.reload_tick.peek() != tick
                                        || *track_switch_gen.peek() != start_track_gen
                                    {
                                        return;
                                    }
                                    fallback_in_flight.set(false);
                                    match res {
                                        Ok(None) => {
                                            buffering.set(false);
                                            playback_error.set(Some(msg));
                                        }
                                        Ok(Some(s)) => {
                                            if s.source != cur_source {
                                                same_source_refreshed.set(false);
                                            }
                                            if s.length_secs > 0 {
                                                player.duration.set(s.length_secs as f64);
                                            }
                                            let mut caps = build_caption_entries(&proxy_fb, &s);
                                            let active_tlang = translate_lang.peek().clone();
                                            if !active_tlang.is_empty() {
                                                caps = rebuild_caption_urls(
                                                    &proxy_fb,
                                                    &caps,
                                                    &active_tlang,
                                                );
                                            }
                                            let cur_cap_opt = *selected_caption.peek();
                                            if let Some(cur_cap) = cur_cap_opt
                                                && cur_cap >= caps.len()
                                            {
                                                let next_cap = pick_preferred_caption(
                                                    &caps,
                                                    &st_s.captions_lang,
                                                    &st_s.ui_language,
                                                    &st_s.language,
                                                );
                                                selected_caption.set(next_cap);
                                                last_caption.set(next_cap);
                                            }
                                            let q_opts = compute_quality_options(&s);
                                            let a_opts = compute_audio_options(&s);
                                            caption_urls.set(caps);
                                            storyboard_sheets.set(Vec::new());
                                            storyboard_registered.set(false);
                                            quality_options.set(q_opts.clone());
                                            audio_options.set(a_opts.clone());
                                            let cur_q = *selected_quality.peek();
                                            if cur_q != 0
                                                && !q_opts.is_empty()
                                                && !q_opts.contains(&cur_q)
                                            {
                                                let fallback_q = q_opts
                                                    .iter()
                                                    .copied()
                                                    .find(|&h| h <= cur_q)
                                                    .or_else(|| q_opts.last().copied())
                                                    .unwrap_or(cur_q);
                                                selected_quality.set(fallback_q);
                                            }
                                            let cur_a = selected_audio.peek().clone();
                                            if let Some(ref lang) = cur_a
                                                && !a_opts.is_empty()
                                                && !a_opts.contains(lang)
                                            {
                                                selected_audio.set(hls_audio_choice(
                                                    &s,
                                                    None,
                                                    st_s.original_audio,
                                                    &st_s.language,
                                                ));
                                            }
                                            if let Some(a) = player.active.write().as_mut() {
                                                a.stream = Some(s);
                                                a.loading = false;
                                                a.error = None;
                                            }
                                            let next_fb = *fallback_gen.peek() + 1;
                                            fallback_gen.set(next_fb);
                                            loaded_key.set((epoch, tick, next_fb));
                                        }
                                        Err(err) => {
                                            buffering.set(false);
                                            let err_text = err.to_string();
                                            let trimmed = err_text.trim();
                                            let is_generic_exhausted = trimmed.is_empty()
                                                || trimmed
                                                    .starts_with("Unable to load video stream");
                                            let final_msg = if trimmed.is_empty()
                                                || (is_generic_exhausted && !msg.trim().is_empty())
                                            {
                                                msg
                                            } else {
                                                err_text
                                            };
                                            playback_error.set(Some(final_msg));
                                        }
                                    }
                                });
                            } else {
                                buffering.set(false);
                                playback_error.set(Some(msg));
                            }
                        } else {
                            buffering.set(false);
                            playback_error.set(Some(msg));
                        }
                    }
                    _ => {}
                }
            }
            if *engine_seq.peek() == seq
                && *player.load_epoch.peek() == epoch
                && *player.reload_tick.peek() == tick
                && playback_error.peek().is_none()
                && let Err(dioxus::document::EvalError::InvalidJs(err_msg)) = eval.await
            {
                tracing::error!(error = %err_msg, "playback script evaluation failed");
                buffering.set(false);
                playback_error.set(Some("Playback engine failed to start".into()));
            }
        });
    });

    // Sync seek requests
    use_effect(move || {
        if let Some((_, secs)) = (player.seek_request)() {
            let s = *upnext_seq.peek() + 1;
            upnext_seq.set(s);
            upnext_countdown.set(None);
            let _ = document::eval(&format!("window.__ytSeek && window.__ytSeek({secs});"));
        }
    });

    // Gate sleep timer loop to only run while a countdown is active
    use_effect(move || {
        let Some(end_ts) = (player.sleep_timer_end)() else {
            return;
        };
        spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if *player.sleep_timer_end.peek() != Some(end_ts) {
                    break;
                }
                if now_unix() >= end_ts {
                    player.sleep_timer_end.set(None);
                    sleep_preset.set("off".into());
                    cancel_upnext(upnext_seq, upnext_countdown);
                    let _ = document::eval("window.__ytPause && window.__ytPause();");
                    let lang = nav.settings.peek().ui_language.clone();
                    show_osd(osd_seq, osd_text, tr(&lang, "Sleep timer paused playback"));
                    break;
                } else if *show_player_settings.peek() {
                    let t = *sleep_ui_tick.peek() + 1;
                    sleep_ui_tick.set(t);
                }
            }
        });
    });

    // Sync settings changes (codec_pref, volume, default_speed)
    use_effect(move || {
        let s = nav.settings.read();
        if *active_codec_pref.peek() != s.codec_pref {
            active_codec_pref.set(s.codec_pref.clone());
            fallback_codec_override.set(None);
            let g = *track_switch_gen.peek() + 1;
            track_switch_gen.set(g);
            fallback_in_flight.set(false);
        }
        if (*prev_settings_vol.peek() - s.volume).abs() > 0.5 {
            prev_settings_vol.set(s.volume);
            let clamped_pct = s.volume.clamp(0.0, 100.0);
            if (*volume.peek() - clamped_pct).abs() > 0.5 {
                volume.set(clamped_pct);
            }
            let norm = clamped_pct / 100.0;
            if (*player.volume.peek() - norm).abs() > 0.005 {
                player.volume.set(norm);
            }
        }
        if (*prev_settings_speed.peek() - s.default_speed).abs() > 0.005 {
            prev_settings_speed.set(s.default_speed);
            let clamped_spd = s.default_speed.clamp(0.25, 3.0);
            if (*selected_speed.peek() - clamped_spd).abs() > 0.005 {
                selected_speed.set(clamped_spd);
            }
            if (*player.playback_rate.peek() - clamped_spd).abs() > 0.005 {
                player.playback_rate.set(clamped_spd);
            }
        }
    });

    // 2-way sync playback speed with PlayerState.playback_rate
    use_effect(move || {
        let pr = (*player.playback_rate.read()).clamp(0.25, 3.0);
        if (*selected_speed.peek() - pr).abs() > 0.005 {
            selected_speed.set(pr);
        }
    });

    use_effect(move || {
        let spd = selected_speed().clamp(0.25, 3.0);
        if (*player.playback_rate.peek() - spd).abs() > 0.005 {
            player.playback_rate.set(spd);
        }
        let live_now = player.active.peek().as_ref().is_some_and(active_is_live);
        let dom_spd = if live_now { 1.0 } else { spd };
        let _ = document::eval(&format!(
            "window.__ytSetSpeed && window.__ytSetSpeed({dom_spd});"
        ));
    });

    // Sync caption changes
    use_effect(move || {
        let idx = selected_caption().map(|i| i as i64).unwrap_or(-1);
        let _ = document::eval(&format!(
            "window.__ytSetCaption && window.__ytSetCaption({idx});"
        ));
    });

    // 2-way sync volume with PlayerState.volume and mute changes
    use_effect(move || {
        let pv_pct = (*player.volume.read() * 100.0).clamp(0.0, 100.0);
        if (*volume.peek() - pv_pct).abs() > 0.5 {
            volume.set(pv_pct);
        }
    });

    use_effect(move || {
        let pct = volume().clamp(0.0, 100.0);
        let v = (pct / 100.0).clamp(0.0, 1.0);
        if (*player.volume.peek() - v).abs() > 0.005 {
            player.volume.set(v);
        }
        let m = (player.muted)();
        let _ = document::eval(&format!("window.__ytSetVol && window.__ytSetVol({v}, {m});"));
    });

    let route = nav.current();
    let force_mini = (player.force_mini)();
    let is_playing = (player.playing)();
    let is_muted = (player.muted)();
    let is_fullscreen = (player.is_fullscreen)();
    let is_audio_only = (player.audio_only)();
    let is_loop = (player.loop_playback)();
    let show_stats = (player.show_stats)();

    let settings_snap = nav.settings.read().clone();
    let cap_list = caption_urls.read().clone();
    let q_opts = quality_options.read().clone();
    let a_opts = audio_options.read().clone();

    let sb_enabled = use_memo(move || nav.settings.read().sponsorblock);
    let sb_bars = use_memo(move || {
        let dur = (player.duration)();
        if dur <= 0.0 || !sb_enabled() {
            return Vec::<(String, f64, f64, u32, &'static str)>::new();
        }
        let active_guard = player.active.read();
        let Some(a) = active_guard.as_ref() else {
            return Vec::new();
        };
        if a.offline_playback.is_some() {
            return Vec::new();
        }
        a.segments
            .iter()
            .filter(|seg| seg.action != "full" && !(seg.start <= 0.0 && seg.end <= 0.0))
            .enumerate()
            .map(|(idx, seg)| {
                let left = ((seg.start / dur) * 100.0).clamp(0.0, 100.0);
                let width = (((seg.end - seg.start) / dur) * 100.0).clamp(0.4, 100.0 - left);
                (
                    format!("{idx}-{}", seg.uuid),
                    left,
                    width,
                    sponsor_category_color(&seg.category),
                    sponsor_category_name(&seg.category),
                )
            })
            .collect()
    });
    let chapter_ticks = use_memo(move || {
        let dur = (player.duration)();
        if dur <= 0.0 {
            return Vec::<(String, f64, String)>::new();
        }
        let active_guard = player.active.read();
        let Some(w) = active_guard.as_ref().and_then(|a| a.watch.as_ref()) else {
            return Vec::new();
        };
        w.chapters
            .iter()
            .enumerate()
            .filter(|(_, ch)| ch.start > 0.0 && ch.start < dur)
            .map(|(idx, ch)| {
                let left = ((ch.start / dur) * 100.0).clamp(0.0, 100.0);
                (format!("{idx}-{}", ch.title), left, ch.title.clone())
            })
            .collect()
    });

    let (
        has_active,
        active_vid_id,
        is_offline,
        is_loading,
        active_err,
        is_live,
        media_title,
        poster_url,
    ) = {
        let active_guard = player.active.read();
        let active_ref = active_guard.as_ref();
        let has_active = active_ref.is_some();
        let active_vid_id = active_ref.map(|a| a.video.id.clone()).unwrap_or_default();
        let is_offline = active_ref.is_some_and(|a| a.offline_playback.is_some());
        let is_loading = active_ref.is_some_and(|a| a.loading);
        let active_err =
            playback_error().or_else(|| active_ref.and_then(|a| a.error.clone()));
        let is_live = active_ref.is_some_and(active_is_live);
        let media_title = active_ref
            .map(|a| {
                if a.video.title.is_empty() {
                    a.video.id.clone()
                } else {
                    a.video.title.clone()
                }
            })
            .unwrap_or_default();
        let poster_url = active_ref
            .map(|a| {
                if a.video.thumbnail.is_empty() {
                    default_thumb(&a.video.id)
                } else {
                    a.video.thumbnail.clone()
                }
            })
            .unwrap_or_default();

        (
            has_active,
            active_vid_id,
            is_offline,
            is_loading,
            active_err,
            is_live,
            media_title,
            poster_url,
        )
    };

    let mode = match (has_active, &route, force_mini) {
        (false, _, _) => PlayerMode::Hidden,
        (true, Route::Watch { .. }, false) => PlayerMode::DockedWatch,
        (true, Route::Shorts { .. }, _) => PlayerMode::DockedShorts,
        (true, _, _) => PlayerMode::Mini,
    };

    let host_class = match mode {
        PlayerMode::Hidden => "player-host mode-hidden",
        PlayerMode::DockedWatch => "player-host mode-docked",
        PlayerMode::DockedShorts => "player-host mode-docked mode-shorts",
        PlayerMode::Mini => "player-host mode-mini",
    };

    let is_mini = mode == PlayerMode::Mini;
    let is_shorts = mode == PlayerMode::DockedShorts;
    let has_active_err = active_err.is_some();
    let status_offline_fallback = if has_active_err && !is_offline && !active_vid_id.is_empty() {
        let dl_snap = ctx.downloads.snapshot();
        let mut offline_entries: Vec<(VideoItem, OfflineEntryMeta)> = Vec::new();
        let mut seen_ids = HashSet::<String>::new();
        for job in &dl_snap {
            if job.status == DownloadStatus::Completed
                && let Some(p) = job.path.as_deref()
                && !p.is_empty()
                && Path::new(p).exists()
                && seen_ids.insert(job.video.id.clone())
            {
                let sub = job
                    .subtitle_path
                    .as_deref()
                    .filter(|sp| !sp.is_empty() && Path::new(sp).is_file())
                    .map(|sp| {
                        (
                            sp.to_string(),
                            job.subtitle_lang.clone().unwrap_or_else(|| "en".into()),
                        )
                    });
                offline_entries.push((job.video.clone(), (p.to_string(), job.is_hls_bundle, sub)));
            }
        }
        if let Some((ov, (opath, ohls, osub))) = offline_entries
            .iter()
            .find(|(v, _)| v.id == active_vid_id)
            .cloned()
        {
            Some((ov, opath, ohls, osub, offline_entries))
        } else {
            player
                .offline_map
                .read()
                .get(&active_vid_id)
                .filter(|(p, _, _)| Path::new(p).exists())
                .cloned()
                .and_then(|(p, hls, sub)| {
                    let valid_sub = sub.filter(|(sp, _)| !sp.is_empty() && Path::new(sp.as_str()).is_file());
                    player.active.peek().as_ref().map(|a| {
                        if seen_ids.insert(a.video.id.clone()) {
                            offline_entries.push((
                                a.video.clone(),
                                (p.clone(), hls, valid_sub.clone()),
                            ));
                        }
                        (a.video.clone(), p, hls, valid_sub, offline_entries)
                    })
                })
        }
    } else {
        None
    };
    let is_pip = (player.pip_window)();
    let ui_lang = settings_snap.ui_language.clone();
    let has_next = player.has_next_candidate(true, settings_snap.hide_shorts);
    let has_prev = player.has_prev_track();
    let is_playing_past_start = use_memo(move || *player.current_time.read() > 3.0);

    let vol_slider_val = if is_muted {
        0
    } else {
        volume().round() as i64
    };

    let on_stage_click: EventHandler<MouseEvent> = EventHandler::new(move |e: MouseEvent| {
        if last_stage_swipe_at
            .peek()
            .is_some_and(|t| t.elapsed() < Duration::from_millis(450))
        {
            return;
        }
        if is_mini && *last_pointer_is_touch.peek() {
            last_stage_tap.set(None);
            let next = *click_seq.peek() + 1;
            click_seq.set(next);
            player.force_mini.set(false);
            let target = player
                .active
                .peek()
                .as_ref()
                .map(|a| (a.video.id.clone(), a.playlist_id.clone()));
            if let Some((vid, pl)) = target {
                nav.navigate(Route::Watch {
                    video_id: vid,
                    playlist_id: pl,
                    start_secs: None,
                });
            }
            return;
        }
        if *show_player_settings.peek() {
            show_player_settings.set(false);
            last_stage_tap.set(None);
            let next = *click_seq.peek() + 1;
            click_seq.set(next);
            return;
        }
        let now = Instant::now();
        let client_x = e.client_coordinates().x;
        let prev_tap = *last_stage_tap.peek();
        if !is_shorts
            && let Some((prev_t, _)) = prev_tap
            && now.duration_since(prev_t) < Duration::from_millis(320)
        {
            let is_touch = *last_pointer_is_touch.peek();
            let (rx, rw) = *shell_rect.peek();
            let approx_frac = if rw > 1.0 {
                Some(((client_x - rx) / rw).clamp(0.0, 1.0))
            } else {
                None
            };
            let wants_seek_sync = approx_frac.is_some_and(|f| !(0.35..=0.65).contains(&f));
            if is_touch || wants_seek_sync || approx_frac.is_none() {
                last_stage_tap.set(None);
                let next = *click_seq.peek() + 1;
                click_seq.set(next);
                if is_touch || wants_seek_sync {
                    last_dbl_seek_at.set(Some(now));
                }
                let el_opt = shell_el.peek().clone();
                spawn(async move {
                    let frac = if let Some(el) = el_opt {
                        match el.get_client_rect().await {
                            Ok(r) if r.size.width > 1.0 => {
                                shell_rect.set((r.origin.x, r.size.width));
                                ((client_x - r.origin.x) / r.size.width).clamp(0.0, 1.0)
                            }
                            _ => approx_frac.unwrap_or(0.5),
                        }
                    } else {
                        approx_frac.unwrap_or(0.5)
                    };
                    if frac < 0.35 {
                        last_dbl_seek_at.set(Some(Instant::now()));
                        cancel_upnext(upnext_seq, upnext_countdown);
                        let _ = document::eval(
                            "const v = document.getElementById('yt-video'); if (v && isFinite(v.currentTime)) { const d = (isFinite(v.duration) && v.duration > 0) ? v.duration : v.currentTime; const target = Math.max(0, Math.min(d, v.currentTime - 10)); v.currentTime = target; if (window.__ytAudio) window.__ytAudio.currentTime = target; } window.__ytShowSeekRipple && window.__ytShowSeekRipple('left', 10);",
                        );
                    } else if frac > 0.65 {
                        last_dbl_seek_at.set(Some(Instant::now()));
                        cancel_upnext(upnext_seq, upnext_countdown);
                        let _ = document::eval(
                            "const v = document.getElementById('yt-video'); if (v && isFinite(v.currentTime)) { const d = (isFinite(v.duration) && v.duration > 0) ? v.duration : (v.currentTime + 10); const target = Math.max(0, Math.min(d, v.currentTime + 10)); v.currentTime = target; if (window.__ytAudio) window.__ytAudio.currentTime = target; } window.__ytShowSeekRipple && window.__ytShowSeekRipple('right', 10);",
                        );
                    }
                });
                return;
            }
        }
        last_stage_tap.set(Some((now, client_x)));
        let seq = *click_seq.peek() + 1;
        click_seq.set(seq);
        spawn(async move {
            tokio::time::sleep(Duration::from_millis(220)).await;
            if *click_seq.peek() == seq {
                let _ = document::eval(
                    "(function(){ if (window.__ytStageSwipeActive || (window.__ytSuppressClickUntil && Date.now() < window.__ytSuppressClickUntil)) return; const shell = document.getElementById('yt-player-shell'); const hasOverlay = !!(shell && shell.querySelector('.player-overlay-controls')); const isTouch = window.__ytLastPointerType === 'touch' || (window.__ytLastTouchAt && (Date.now() - window.__ytLastTouchAt) < 1200); if (isTouch && hasOverlay) { if (window.__ytCtrlVisible) { window.__ytHideControlsNow && window.__ytHideControlsNow(true); } else { window.__ytTouchControls && window.__ytTouchControls(); } } else { window.__ytPlayPause && window.__ytPlayPause(); } })();",
                );
            }
        });
    });

    let ctx_dbl = ctx.clone();
    let on_stage_dblclick: EventHandler<MouseEvent> = EventHandler::new(move |e: MouseEvent| {
        let next = *click_seq.peek() + 1;
        click_seq.set(next);
        last_stage_tap.set(None);
        if last_dbl_seek_at
            .peek()
            .is_some_and(|t| t.elapsed() < Duration::from_millis(350))
            || last_stage_swipe_at
                .peek()
                .is_some_and(|t| t.elapsed() < Duration::from_millis(450))
        {
            return;
        }
        if is_shorts {
            let _ = document::eval("window.__ytShortsDblClick && window.__ytShortsDblClick();");
            return;
        }
        let client_x = e.client_coordinates().x;
        let el_opt = shell_el.peek().clone();
        let ctx_dbl = ctx_dbl.clone();
        spawn(async move {
            let frac = if let Some(el) = el_opt {
                match el.get_client_rect().await {
                    Ok(r) if r.size.width > 1.0 => {
                        shell_rect.set((r.origin.x, r.size.width));
                        ((client_x - r.origin.x) / r.size.width).clamp(0.0, 1.0)
                    }
                    _ => 0.5,
                }
            } else {
                0.5
            };
            if frac < 0.35 {
                cancel_upnext(upnext_seq, upnext_countdown);
                let _ = document::eval(
                    "const v = document.getElementById('yt-video'); if (v && isFinite(v.currentTime)) { const d = (isFinite(v.duration) && v.duration > 0) ? v.duration : v.currentTime; const target = Math.max(0, Math.min(d, v.currentTime - 10)); v.currentTime = target; if (window.__ytAudio) window.__ytAudio.currentTime = target; } window.__ytShowSeekRipple && window.__ytShowSeekRipple('left', 10);",
                );
            } else if frac > 0.65 {
                cancel_upnext(upnext_seq, upnext_countdown);
                let _ = document::eval(
                    "const v = document.getElementById('yt-video'); if (v && isFinite(v.currentTime)) { const d = (isFinite(v.duration) && v.duration > 0) ? v.duration : (v.currentTime + 10); const target = Math.max(0, Math.min(d, v.currentTime + 10)); v.currentTime = target; if (window.__ytAudio) window.__ytAudio.currentTime = target; } window.__ytShowSeekRipple && window.__ytShowSeekRipple('right', 10);",
                );
            } else if is_mini {
                player.force_mini.set(false);
                let target = player
                    .active
                    .peek()
                    .as_ref()
                    .map(|a| (a.video.id.clone(), a.playlist_id.clone()));
                if let Some((vid, pl)) = target {
                    nav.navigate(Route::Watch {
                        video_id: vid,
                        playlist_id: pl,
                        start_secs: None,
                    });
                }
            } else {
                toggle_fullscreen(&ctx_dbl, player);
            }
        });
    });

    let on_vol_input = move |e: FormEvent| {
        if let Ok(v) = e.value().parse::<f64>() {
            let clamped = v.clamp(0.0, 100.0);
            volume.set(clamped);
            if clamped > 0.0 {
                if *player.muted.peek() {
                    player.muted.set(false);
                }
                if *sb_muted_active.peek() {
                    sb_muted_active.set(false);
                    let _ = document::eval(
                        "window.__ytOverrideSbMute && window.__ytOverrideSbMute();",
                    );
                }
            }
        }
    };

    let on_vol_change = {
        let store = ctx.store.clone();
        move |e: FormEvent| {
            if let Ok(v) = e.value().parse::<f64>() {
                let clamped = v.clamp(0.0, 100.0);
                if let Ok(s) = store.update_settings(|s| s.volume = clamped) {
                    nav.settings.set((*s).clone());
                }
            }
        }
    };

    let controls_shown = !is_playing || show_player_settings() || controls_visible();
    let mut shell_class = String::from("player-shell");
    if !is_playing || show_player_settings() {
        shell_class.push_str(" is-paused controls-visible");
    } else {
        if controls_shown {
            shell_class.push_str(" controls-visible");
        }
        if cursor_hidden() {
            shell_class.push_str(" cursor-hidden");
        }
    }

    rsx! {
        div { id: "yt-player-host", class: "{host_class}",
            if is_mini {
                div { class: "mini-header",
                    span {
                        class: "mini-title",
                        title: "{media_title}",
                        onclick: move |_| {
                            player.force_mini.set(false);
                            let target = player
                                .active
                                .peek()
                                .as_ref()
                                .map(|a| (a.video.id.clone(), a.playlist_id.clone()));
                            if let Some((vid, pl)) = target {
                                nav.navigate(Route::Watch {
                                    video_id: vid,
                                    playlist_id: pl,
                                    start_secs: None,
                                });
                            }
                        },
                        "{media_title}"
                    }
                    button {
                        class: "icon-btn mini-header-close",
                        r#type: "button",
                        title: tr(&ui_lang, "Close"),
                        onclick: {
                            let store = ctx.store.clone();
                            move |_| {
                                if *player.is_fullscreen.peek() {
                                    player.is_fullscreen.set(false);
                                    set_native_fullscreen(false);
                                }
                                if *player.pip_window.peek() {
                                    player.pip_window.set(false);
                                    let st = store.settings_snapshot();
                                    set_pip_window(false, Some((st.window_width, st.window_height)));
                                }
                                player.close();
                            }
                        },
                        IconClose { size: 16 }
                    }
                }
            }

            div {
                id: "yt-player-shell",
                class: "{shell_class}",
                style: "position: relative; z-index: 1;",
                onmounted: move |e| {
                    let data = e.data();
                    shell_el.set(Some(data.clone()));
                    spawn(async move {
                        if let Ok(r) = data.get_client_rect().await {
                            shell_rect.set((r.origin.x, r.size.width));
                        }
                    });
                },
                onpointerdown: move |e: PointerEvent| {
                    let ptype = e.pointer_type();
                    last_pointer_is_touch.set(ptype == "touch" || ptype == "pen");
                },
                onmouseleave: move |_| {
                    if !*show_player_settings.peek() {
                        let _ = document::eval(
                            "window.__ytHideControlsNow && window.__ytHideControlsNow();",
                        );
                    }
                },
                video {
                    id: "yt-video",
                    class: "video-el",
                    style: if is_audio_only { "opacity: 0; position: absolute; inset: 0; pointer-events: none;" } else { "" },
                    poster: "{poster_url}",
                    preload: "metadata",
                    controls: false,
                    playsinline: true,
                    crossorigin: "anonymous",
                    onclick: on_stage_click,
                    ondoubleclick: on_stage_dblclick,
                    for (idx, cap) in cap_list.iter().enumerate() {
                        track {
                            key: "{cap.proxy_url}-{idx}",
                            kind: "subtitles",
                            label: "{cap.name}",
                            srclang: "{cap.lang}",
                            src: "{cap.proxy_url}",
                        }
                    }
                }

                if is_audio_only {
                    div {
                        style: "position: absolute; inset: 0; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 10px; background: #000; z-index: 1; cursor: pointer;",
                        onclick: on_stage_click,
                        ondoubleclick: on_stage_dblclick,
                        if !poster_url.is_empty() {
                            img {
                                src: "{poster_url}",
                                alt: "{media_title}",
                                style: "position: absolute; inset: 0; width: 100%; height: 100%; object-fit: cover; opacity: 0.42;",
                            }
                        }
                        div {
                            class: "audio-only-pill",
                            IconAudioOnly { size: 22 }
                            span { {tr(&ui_lang, "Audio only mode")} }
                        }
                    }
                }

                if !is_mini && is_loading {
                    div { class: "player-status-overlay",
                        div { class: "yt-spinner" }
                        span { class: "player-status-title", {tr(&ui_lang, "Loading...")} }
                    }
                } else if let Some(err) = active_err && !is_mini {
                        {
                            let terminal_unavail = is_terminal_unavailable_error(&err);
                            let needs_signin = is_auth_required_error(&err) && !(auth.signed_in)();
                            rsx! {
                                div { class: "player-status-overlay",
                                    span { class: "player-status-msg", {tr_str(&ui_lang, &err)} }
                                    div { class: "player-status-actions",
                                        if needs_signin {
                                            button {
                                                class: "btn btn-primary",
                                                r#type: "button",
                                                onclick: move |_| auth.open_add_account(),
                                                {tr(&ui_lang, "Sign in")}
                                            }
                                        }
                                        if !terminal_unavail {
                                            button {
                                                class: if needs_signin { "btn" } else { "btn btn-primary" },
                                                r#type: "button",
                                                onclick: {
                                                    let yt = ctx.yt.clone();
                                                    let vid = active_vid_id.clone();
                                                    move |_| {
                                                        if !vid.is_empty() {
                                                            yt.invalidate_stream(&vid);
                                                        }
                                                        let is_live_now = player
                                                            .active
                                                            .peek()
                                                            .as_ref()
                                                            .is_some_and(active_is_live);
                                                        let resume_t = *player.current_time.peek();
                                                        if !is_live_now && resume_t > 5.0 {
                                                            player.initial_seek.set(Some(resume_t));
                                                        }
                                                        player.reload_current();
                                                    }
                                                },
                                                {tr(&ui_lang, "Retry")}
                                            }
                                        }
                                        if let Some((ov, opath, ohls, osub, oentries)) = status_offline_fallback.clone() {
                                            button {
                                                class: "btn",
                                                r#type: "button",
                                                onclick: move |_| {
                                                    let idx = oentries
                                                        .iter()
                                                        .position(|(v, _)| v.id == ov.id)
                                                        .unwrap_or(0);
                                                    if !oentries.is_empty() {
                                                        player.set_offline_queue(oentries.clone(), idx);
                                                    }
                                                    player.open_offline(
                                                        ov.clone(),
                                                        opath.clone(),
                                                        ohls,
                                                        osub.clone(),
                                                    );
                                                },
                                                IconPlay { size: 15 }
                                                span { {tr(&ui_lang, "Play Offline")} }
                                            }
                                        }
                                        if terminal_unavail && has_next {
                                            button {
                                                class: "btn btn-primary",
                                                r#type: "button",
                                                onclick: move |_| {
                                                    if matches!(nav.current(), Route::Shorts { .. }) {
                                                        player.request_shorts_step(1);
                                                    } else {
                                                        let hide_shorts = nav.settings.peek().hide_shorts;
                                                        if let Some(next) = player.advance_next(true, hide_shorts)
                                                            && matches!(nav.current(), Route::Watch { .. })
                                                        {
                                                            let next_pl = player
                                                                .active
                                                                .peek()
                                                                .as_ref()
                                                                .and_then(|a| a.playlist_id.clone());
                                                            nav.navigate(Route::Watch {
                                                                video_id: next.id,
                                                                playlist_id: next_pl,
                                                                start_secs: None,
                                                            });
                                                        }
                                                    }
                                                },
                                                IconNext { size: 15 }
                                                span { {tr(&ui_lang, "Next Video")} }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                } else if !is_mini && buffering() {
                    div {
                        class: "player-status-overlay is-buffering",
                        div { class: "yt-spinner" }
                        span { class: "player-status-title", {tr(&ui_lang, "Buffering...")} }
                    }
                }

                if let Some((_, ref next_v, secs)) = upnext_countdown()
                    && !is_shorts
                {
                    {
                        let next_thumb = if next_v.thumbnail.is_empty() {
                            default_thumb(&next_v.id)
                        } else {
                            next_v.thumbnail.clone()
                        };
                        let next_title = next_v.title.clone();
                        let next_chan = next_v.channel_name.clone();
                        rsx! {
                            div {
                                class: "upnext-overlay",
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                ondoubleclick: move |e: MouseEvent| e.stop_propagation(),
                                div {
                                    class: "upnext-card",
                                    div {
                                        style: "font-size: 0.75rem; font-weight: 600; opacity: 0.85;",
                                        {format!("{} · {} {}s", tr(&ui_lang, "Up next"), tr(&ui_lang, "Playing next in"), secs)}
                                    }
                                    div {
                                        style: "display: flex; align-items: center; gap: 0.625rem;",
                                        img {
                                            src: "{next_thumb}",
                                            alt: "{next_title}",
                                            style: "width: 96px; height: 54px; object-fit: cover; border-radius: 8px; flex-shrink: 0; background: #111;",
                                        }
                                        div {
                                            style: "min-width: 0; flex: 1;",
                                            div {
                                                style: "font-size: 0.84375rem; font-weight: 700; overflow: hidden; text-overflow: ellipsis; display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical;",
                                                "{next_title}"
                                            }
                                            if !next_chan.is_empty() {
                                                div {
                                                    style: "font-size: 0.75rem; opacity: 0.78; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; margin-top: 2px;",
                                                    "{next_chan}"
                                                }
                                            }
                                        }
                                    }
                                    div {
                                        style: "display: flex; align-items: center; justify-content: flex-end; gap: 8px;",
                                        button {
                                            class: "btn",
                                            r#type: "button",
                                            onclick: move |_| {
                                                let s = *upnext_seq.peek() + 1;
                                                upnext_seq.set(s);
                                                upnext_countdown.set(None);
                                            },
                                            {tr(&ui_lang, "Cancel")}
                                        }
                                        button {
                                            class: "btn btn-primary",
                                            r#type: "button",
                                            onclick: move |_| {
                                                advance_upnext(
                                                    player,
                                                    nav,
                                                    upnext_seq,
                                                    upnext_countdown,
                                                );
                                            },
                                            {tr(&ui_lang, "Play now")}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some((_, ref msg)) = osd_text() {
                    div { class: "player-osd", "{msg}" }
                }

                div {
                    id: "yt-seek-ripple",
                    class: "player-seek-ripple",
                    aria_hidden: "true",
                }

                div {
                    id: "yt-swipe-hud",
                    class: "player-swipe-hud",
                    div { class: "player-swipe-hud-row",
                        span { id: "yt-swipe-delta", class: "player-swipe-delta", "+0:00" }
                        span { id: "yt-swipe-time", class: "player-swipe-time", "0:00 / 0:00" }
                    }
                    div { class: "player-swipe-track",
                        div { id: "yt-swipe-fill", class: "player-swipe-fill" }
                    }
                }

                if !is_mini {
                    ManualSponsorSkipButton {
                        is_offline,
                        sponsorblock_enabled: settings_snap.sponsorblock,
                        sb_server: settings_snap.sponsorblock_server.clone(),
                        sb_user_id: settings_snap.sb_user_id.clone(),
                        sb_vote_seq,
                        sb_vote_status,
                        ui_lang: ui_lang.clone(),
                    }
                }

                if show_stats && !is_mini && !is_shorts {
                    PlayerStatsOverlay {
                        active_vid_id: active_vid_id.clone(),
                        buffered_secs,
                        playback_stats,
                        actual_video_res,
                        selected_speed,
                        volume,
                        is_muted,
                        ui_lang: ui_lang.clone(),
                    }
                }

                if let Some((uuid, cat, from_secs)) = sb_toast() {
                    div { class: "toast-banner",
                        span { {format!("{} {cat}", tr(&ui_lang, "Skipped"))} }
                        div { class: "row-gap",
                            button {
                                class: "btn",
                                onclick: {
                                    let u_unskip = uuid.clone();
                                    move |_| {
                                        let u = serde_json::to_string(&u_unskip).unwrap_or_else(|_| "\"\"".into());
                                        let _ = document::eval(&format!(
                                            "window.__ytUnskip && window.__ytUnskip({u}, {from_secs});"
                                        ));
                                        sb_toast.set(None);
                                    }
                                },
                                {tr(&ui_lang, "Unskip")}
                            }
                            div { class: "sb-vote-row",
                                button {
                                    class: "icon-btn",
                                    r#type: "button",
                                    title: tr(&ui_lang, "Upvote"),
                                    onclick: {
                                        let srv = ctx.services.clone();
                                        let srv_url = settings_snap.sponsorblock_server.clone();
                                        let uid = settings_snap.sb_user_id.clone();
                                        let u = uuid.clone();
                                        let lang = ui_lang.clone();
                                        move |_| {
                                            trigger_sb_vote(
                                                srv.clone(),
                                                srv_url.clone(),
                                                u.clone(),
                                                uid.clone(),
                                                true,
                                                sb_vote_seq,
                                                sb_vote_status,
                                                lang.clone(),
                                            );
                                        }
                                    },
                                    IconThumbUp { size: 13 }
                                }
                                button {
                                    class: "icon-btn",
                                    r#type: "button",
                                    title: tr(&ui_lang, "Downvote"),
                                    onclick: {
                                        let srv = ctx.services.clone();
                                        let srv_url = settings_snap.sponsorblock_server.clone();
                                        let uid = settings_snap.sb_user_id.clone();
                                        let u = uuid.clone();
                                        let lang = ui_lang.clone();
                                        move |_| {
                                            trigger_sb_vote(
                                                srv.clone(),
                                                srv_url.clone(),
                                                u.clone(),
                                                uid.clone(),
                                                false,
                                                sb_vote_seq,
                                                sb_vote_status,
                                                lang.clone(),
                                            );
                                        }
                                    },
                                    IconThumbDown { size: 13 }
                                }
                                if let Some((_, ref vote_u, ref msg)) = sb_vote_status()
                                    && vote_u == &uuid
                                {
                                    span { style: "font-size: 0.6875rem; opacity: 0.9;", "{msg}" }
                                }
                            }
                            button {
                                class: "icon-btn",
                                r#type: "button",
                                title: tr(&ui_lang, "Close"),
                                onclick: move |_| sb_toast.set(None),
                                IconClose { size: 14 }
                            }
                        }
                    }
                }

                if show_player_settings() && !is_mini && !is_shorts {
                    div {
                        style: "position: absolute; inset: 0; z-index: 11;",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            show_player_settings.set(false);
                        },
                    }
                    div {
                        class: "player-settings-pop",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        if !is_offline && !q_opts.is_empty() {
                            div { class: "player-settings-row",
                                span { {tr(&ui_lang, "Quality")} }
                                select {
                                    class: "ctrl-select",
                                    value: "{selected_quality()}",
                                    onchange: move |e| {
                                        if let Ok(q) = e.value().parse::<u32>() {
                                            let g = *track_switch_gen.peek() + 1;
                                            track_switch_gen.set(g);
                                            fallback_in_flight.set(false);
                                            fallback_codec_override.set(None);
                                            selected_quality.set(q);
                                        }
                                        let _ = document::eval(
                                            "if (document.activeElement && document.activeElement.blur) document.activeElement.blur();",
                                        );
                                    },
                                    option {
                                        value: "0",
                                        selected: selected_quality() == 0,
                                        {tr(&ui_lang, "Auto")}
                                    }
                                    for q in q_opts.iter().copied() {
                                        option {
                                            value: "{q}",
                                            selected: q == selected_quality(),
                                            "{q}p"
                                        }
                                    }
                                }
                            }
                        }
                        if !is_offline && a_opts.len() > 1 {
                            div { class: "player-settings-row",
                                span { {tr(&ui_lang, "Audio track")} }
                                select {
                                    class: "ctrl-select",
                                    value: "{selected_audio().unwrap_or_default()}",
                                    onchange: move |e| {
                                        let v = e.value();
                                        let g = *track_switch_gen.peek() + 1;
                                        track_switch_gen.set(g);
                                        fallback_in_flight.set(false);
                                        selected_audio.set((!v.is_empty()).then_some(v));
                                        let _ = document::eval(
                                            "if (document.activeElement && document.activeElement.blur) document.activeElement.blur();",
                                        );
                                    },
                                    for lang in a_opts.iter() {
                                        option {
                                            value: "{lang}",
                                            selected: selected_audio().as_deref() == Some(lang.as_str()),
                                            "{lang}"
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "player-settings-row",
                            span { {tr(&ui_lang, "Speed")} }
                            select {
                                class: "ctrl-select",
                                value: "{selected_speed()}",
                                onchange: move |e| {
                                    if let Ok(s) = e.value().parse::<f64>() {
                                        selected_speed.set(s);
                                    }
                                    let _ = document::eval(
                                        "if (document.activeElement && document.activeElement.blur) document.activeElement.blur();",
                                    );
                                },
                                for spd in SPEED_OPTIONS {
                                    option {
                                        value: "{spd}",
                                        selected: (selected_speed() - spd).abs() < 0.01,
                                        "{spd}x"
                                    }
                                }
                            }
                        }
                        if !cap_list.is_empty() {
                            div { class: "player-settings-row",
                                span { {tr(&ui_lang, "Captions")} }
                                select {
                                    class: "ctrl-select",
                                    value: "{selected_caption().map(|i| i as i64).unwrap_or(-1)}",
                                    onchange: move |e| {
                                        let val = e.value().parse::<i64>().unwrap_or(-1);
                                        let next_cap = (val >= 0).then_some(val as usize);
                                        if let Some(idx) = next_cap {
                                            last_caption.set(Some(idx));
                                        }
                                        selected_caption.set(next_cap);
                                        let _ = document::eval(
                                            "if (document.activeElement && document.activeElement.blur) document.activeElement.blur();",
                                        );
                                    },
                                    option {
                                        value: "-1",
                                        selected: selected_caption().is_none(),
                                        {tr(&ui_lang, "Off")}
                                    }
                                    for (idx, cap) in cap_list.iter().enumerate() {
                                        option {
                                            value: "{idx}",
                                            selected: selected_caption() == Some(idx),
                                            "{cap.name}"
                                        }
                                    }
                                }
                            }
                            {
                                let ref_idx = selected_caption().unwrap_or(0);
                                let can_translate = !is_offline
                                    && cap_list
                                        .get(ref_idx)
                                        .or_else(|| cap_list.first())
                                        .is_some_and(|c| c.is_translatable);
                                rsx! {
                                    if can_translate {
                                        div { class: "player-settings-row",
                                            span { {tr(&ui_lang, "Auto-translate")} }
                                            select {
                                                class: "ctrl-select",
                                                value: "{translate_lang()}",
                                                onchange: {
                                                    let proxy = ctx.proxy.clone();
                                                    move |e| {
                                                        let tlang = e.value();
                                                        translate_lang.set(tlang.clone());
                                                        let rebuilt = rebuild_caption_urls(
                                                            &proxy,
                                                            &caption_urls.peek(),
                                                            &tlang,
                                                        );
                                                        caption_urls.set(rebuilt.clone());
                                                        if !tlang.is_empty() && selected_caption.peek().is_none() && !rebuilt.is_empty() {
                                                            let target_idx = (*last_caption.peek())
                                                                .filter(|&i| i < rebuilt.len())
                                                                .unwrap_or(0);
                                                            last_caption.set(Some(target_idx));
                                                            selected_caption.set(Some(target_idx));
                                                        }
                                                        let cap_idx = (*selected_caption.peek()).map(|i| i as i64).unwrap_or(-1);
                                                        let _ = document::eval(&format!(
                                                            "setTimeout(() => window.__ytSetCaption && window.__ytSetCaption({cap_idx}), 50); if (document.activeElement && document.activeElement.blur) document.activeElement.blur();"
                                                        ));
                                                    }
                                                },
                                                option {
                                                    value: "",
                                                    selected: translate_lang().is_empty(),
                                                    {tr(&ui_lang, "Original")}
                                                }
                                                for (code, label) in TRANSLATE_LANGS {
                                                    option {
                                                        value: "{code}",
                                                        selected: translate_lang() == code,
                                                        "{label}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "player-settings-row",
                            {
                                let _ = sleep_ui_tick();
                                let remaining_mins = (player.sleep_timer_end)().map(|ts| {
                                    let diff = (ts - now_unix()).max(0);
                                    (diff + 59) / 60
                                });
                                rsx! {
                                    span {
                                        if let Some(mins) = remaining_mins {
                                            {format!("{} ({}m)", tr(&ui_lang, "Sleep timer"), mins)}
                                        } else {
                                            {tr(&ui_lang, "Sleep timer")}
                                        }
                                    }
                                }
                            }
                            {
                                let timer_val = if (player.sleep_timer_end_of_video)() {
                                    "end".to_string()
                                } else if (player.sleep_timer_end)().is_some() {
                                    sleep_preset()
                                } else {
                                    "off".to_string()
                                };
                                rsx! {
                                    select {
                                        class: "ctrl-select",
                                        value: "{timer_val}",
                                        onchange: move |e| {
                                            let val = e.value();
                                            match val.as_str() {
                                                "end" => {
                                                    player.sleep_timer_end.set(None);
                                                    player.sleep_timer_end_of_video.set(true);
                                                    sleep_preset.set("end".into());
                                                }
                                                "15" | "30" | "45" | "60" => {
                                                    if let Ok(mins) = val.parse::<i64>() {
                                                        player.sleep_timer_end.set(Some(now_unix() + mins * 60));
                                                        player.sleep_timer_end_of_video.set(false);
                                                        sleep_preset.set(val);
                                                    }
                                                }
                                                _ => {
                                                    player.sleep_timer_end.set(None);
                                                    player.sleep_timer_end_of_video.set(false);
                                                    sleep_preset.set("off".into());
                                                }
                                            }
                                            let _ = document::eval(
                                                "if (document.activeElement && document.activeElement.blur) document.activeElement.blur();",
                                            );
                                        },
                                        option { value: "off", selected: timer_val == "off", {tr(&ui_lang, "Off")} }
                                        option { value: "15", selected: timer_val == "15", "15m" }
                                        option { value: "30", selected: timer_val == "30", "30m" }
                                        option { value: "45", selected: timer_val == "45", "45m" }
                                        option { value: "60", selected: timer_val == "60", "60m" }
                                        option { value: "end", selected: timer_val == "end", {tr(&ui_lang, "End of video")} }
                                    }
                                }
                            }
                        }
                        button {
                            class: "popover-item",
                            r#type: "button",
                            style: "font-size: 0.78125rem; color: #fff;",
                            onclick: move |_| {
                                let next = !*player.loop_playback.peek();
                                player.loop_playback.set(next);
                            },
                            span { style: "display: inline-flex; align-items: center; gap: 0.375rem;",
                                IconLoop { size: 15 }
                                {tr(&ui_lang, "Loop video")}
                            }
                            span { {if is_loop { tr(&ui_lang, "On") } else { tr(&ui_lang, "Off") }} }
                        }
                        if !is_offline {
                            button {
                                class: "popover-item",
                                r#type: "button",
                                style: "font-size: 0.78125rem; color: #fff;",
                                onclick: move |_| {
                                    let next = !*player.audio_only.peek();
                                    let g = *track_switch_gen.peek() + 1;
                                    track_switch_gen.set(g);
                                    fallback_in_flight.set(false);
                                    player.audio_only.set(next);
                                },
                                span { style: "display: inline-flex; align-items: center; gap: 0.375rem;",
                                    IconAudioOnly { size: 15 }
                                    {tr(&ui_lang, "Audio only mode")}
                                }
                                span { {if is_audio_only { tr(&ui_lang, "On") } else { tr(&ui_lang, "Off") }} }
                            }
                        }
                        button {
                            class: "popover-item",
                            r#type: "button",
                            style: "font-size: 0.78125rem; color: #fff;",
                            onclick: move |_| {
                                let next = !*player.show_stats.peek();
                                player.show_stats.set(next);
                            },
                            span { style: "display: inline-flex; align-items: center; gap: 0.375rem;",
                                IconStats { size: 15 }
                                {tr(&ui_lang, "Stats for nerds")}
                            }
                            span { {if show_stats { tr(&ui_lang, "On") } else { tr(&ui_lang, "Off") }} }
                        }
                        if !is_offline && !active_vid_id.is_empty() {
                            button {
                                class: "popover-item",
                                r#type: "button",
                                style: "font-size: 0.78125rem; color: #fff;",
                                onclick: move |_| {
                                    let next = !*sb_submit_open.peek();
                                    sb_submit_open.set(next);
                                },
                                span { {tr(&ui_lang, "Submit SponsorBlock segment")} }
                                span { if sb_submit_open() { "−" } else { "+" } }
                            }
                            if sb_submit_open() {
                                div { class: "sb-submit-box",
                                    div { class: "row-gap", style: "gap: 0.375rem;",
                                        button {
                                            class: "btn",
                                            r#type: "button",
                                            style: "flex: 1; padding: 0.25rem 0.375rem; font-size: 0.71875rem; justify-content: center;",
                                            onclick: move |_| {
                                                sb_mark_start.set(Some(*player.current_time.peek()));
                                                sb_submit_msg.set(None);
                                            },
                                            if let Some(s) = sb_mark_start() {
                                                {format!("{} ({})", tr(&ui_lang, "Mark Start"), format_duration(s.max(0.0) as u64))}
                                            } else {
                                                {tr(&ui_lang, "Mark Start")}
                                            }
                                        }
                                        button {
                                            class: "btn",
                                            r#type: "button",
                                            style: "flex: 1; padding: 0.25rem 0.375rem; font-size: 0.71875rem; justify-content: center;",
                                            onclick: move |_| {
                                                sb_mark_end.set(Some(*player.current_time.peek()));
                                                sb_submit_msg.set(None);
                                            },
                                            if let Some(e) = sb_mark_end() {
                                                {format!("{} ({})", tr(&ui_lang, "Mark End"), format_duration(e.max(0.0) as u64))}
                                            } else {
                                                {tr(&ui_lang, "Mark End")}
                                            }
                                        }
                                    }
                                    div { class: "row-gap", style: "gap: 6px;",
                                        select {
                                            class: "ctrl-select",
                                            style: "flex: 1;",
                                            value: "{sb_submit_cat()}",
                                            onchange: move |e| sb_submit_cat.set(e.value()),
                                            for cat in [
                                                "sponsor",
                                                "selfpromo",
                                                "interaction",
                                                "intro",
                                                "outro",
                                                "preview",
                                                "filler",
                                                "music_offtopic",
                                            ] {
                                                option {
                                                    value: "{cat}",
                                                    selected: sb_submit_cat() == cat,
                                                    "{sponsor_category_name(cat)}"
                                                }
                                            }
                                        }
                                        button {
                                            class: "btn btn-primary",
                                            r#type: "button",
                                            style: "padding: 0.25rem 0.625rem; font-size: 0.71875rem;",
                                            disabled: sb_submitting() || sb_mark_start().is_none() || sb_mark_end().is_none(),
                                            onclick: {
                                                let services = ctx.services.clone();
                                                let vid = active_vid_id.clone();
                                                let st_sb = settings_snap.clone();
                                                let epoch = *player.load_epoch.peek();
                                                let lang = ui_lang.clone();
                                                move |_| {
                                                    let (Some(start), Some(end)) = (*sb_mark_start.peek(), *sb_mark_end.peek()) else {
                                                        return;
                                                    };
                                                    if *sb_submitting.peek() {
                                                        return;
                                                    }
                                                    sb_submitting.set(true);
                                                    sb_submit_msg.set(None);
                                                    let services = services.clone();
                                                    let vid = vid.clone();
                                                    let cat = sb_submit_cat.peek().clone();
                                                    let sb_server = st_sb.sponsorblock_server.clone();
                                                    let sb_user_id = st_sb.sb_user_id.clone();
                                                    let st_reload = st_sb.clone();
                                                    let lang = lang.clone();
                                                    spawn(async move {
                                                        match services
                                                            .sponsor_submit(
                                                                &sb_server,
                                                                &vid,
                                                                start,
                                                                end,
                                                                &cat,
                                                                "skip",
                                                                &sb_user_id,
                                                            )
                                                            .await
                                                        {
                                                            Ok(()) => {
                                                                sb_mark_start.set(None);
                                                                sb_mark_end.set(None);
                                                                sb_submit_msg.set(Some((
                                                                    false,
                                                                    tr(&lang, "Submitted").into(),
                                                                )));
                                                                let active_cats: Vec<String> = st_reload
                                                                    .sb_actions
                                                                    .iter()
                                                                    .filter(|(_, act)| act.as_str() != "off")
                                                                    .map(|(c, _)| c.clone())
                                                                    .collect();
                                                                if let Ok(segs) = services
                                                                    .sponsor_segments(&vid, &sb_server, &active_cats)
                                                                    .await
                                                                    && *player.load_epoch.peek() == epoch
                                                                {
                                                                    if let Some(a) = player.active.write().as_mut() {
                                                                        a.segments = segs.clone();
                                                                    }
                                                                    let active_segs = filter_active_sb(&segs, &st_reload);
                                                                    let sb_json = serde_json::to_string(&active_segs)
                                                                        .unwrap_or_else(|_| "[]".into());
                                                                    let _ = document::eval(&format!(
                                                                        "window.__ytUpdateSb && window.__ytUpdateSb({sb_json});"
                                                                    ));
                                                                }
                                                            }
                                                            Err(e) => {
                                                                sb_submit_msg.set(Some((true, e.to_string())));
                                                            }
                                                        }
                                                        sb_submitting.set(false);
                                                    });
                                                }
                                            },
                                            {tr(&ui_lang, "Submit")}
                                        }
                                    }
                                    if let Some((is_err, ref msg)) = sb_submit_msg() {
                                        div {
                                            style: if is_err {
                                                "font-size: 0.6875rem; color: var(--err-text);"
                                            } else {
                                                "font-size: 0.6875rem; color: #8be28b;"
                                            },
                                            "{msg}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if is_shorts && !has_active_err {
                    ShortsProgressOverlay {}
                } else if !is_shorts && !is_mini && !is_loading && !has_active_err {
                    div {
                        class: "player-overlay-controls",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        ondoubleclick: move |e: MouseEvent| e.stop_propagation(),
                        PlayerSeekBar {
                            seek_el,
                            seek_rect,
                            buffered_secs,
                            scrub_frac,
                            hover_frac,
                            storyboard_sheets,
                            storyboard_registered,
                            heatmap_path,
                            sb_bars,
                            chapter_ticks,
                            controls_shown,
                        }

                        div { class: "ctrl-row",
                            button {
                                class: "ctrl-btn",
                                r#type: "button",
                                title: tr(&ui_lang, "Previous"),
                                disabled: !has_prev && !is_playing_past_start(),
                                onclick: move |_| {
                                    if let Some(prev) = player.step_prev()
                                        && matches!(nav.current(), Route::Watch { .. })
                                    {
                                        let prev_pl = player
                                            .active
                                            .peek()
                                            .as_ref()
                                            .and_then(|a| a.playlist_id.clone());
                                        nav.navigate(Route::Watch {
                                            video_id: prev.id,
                                            playlist_id: prev_pl,
                                            start_secs: None,
                                        });
                                    }
                                },
                                IconPrev { size: 18 }
                            }

                            button {
                                class: "ctrl-btn",
                                r#type: "button",
                                title: tr(&ui_lang, if is_playing { "Pause" } else { "Play" }),
                                onclick: move |_| {
                                    let _ = document::eval("window.__ytPlayPause && window.__ytPlayPause();");
                                },
                                if is_playing {
                                    IconPause { size: 20 }
                                } else {
                                    IconPlay { size: 20 }
                                }
                            }

                            button {
                                class: "ctrl-btn",
                                r#type: "button",
                                title: tr(&ui_lang, "Next"),
                                disabled: !has_next,
                                onclick: move |_| {
                                    let hide_shorts = nav.settings.peek().hide_shorts;
                                    if let Some(next) = player.advance_next(true, hide_shorts)
                                        && matches!(nav.current(), Route::Watch { .. })
                                    {
                                        let next_pl = player
                                            .active
                                            .peek()
                                            .as_ref()
                                            .and_then(|a| a.playlist_id.clone());
                                        nav.navigate(Route::Watch {
                                            video_id: next.id,
                                            playlist_id: next_pl,
                                            start_secs: None,
                                        });
                                    }
                                },
                                IconNext { size: 18 }
                            }

                            button {
                                class: "ctrl-btn mobile-hide-ctrl",
                                r#type: "button",
                                title: tr(&ui_lang, if is_muted || sb_muted_active() || volume() <= 1.0 { "Unmute" } else { "Mute" }),
                                onclick: {
                                    let ctx_m = ctx.clone();
                                    move |_| {
                                        toggle_mute(&ctx_m, nav, player, volume, sb_muted_active);
                                    }
                                },
                                if is_muted || sb_muted_active() || volume() <= 1.0 {
                                    IconVolumeMute { size: 18 }
                                } else {
                                    IconVolumeHigh { size: 18 }
                                }
                            }

                            input {
                                r#type: "range",
                                class: "vol-slider",
                                min: "0",
                                max: "100",
                                value: "{vol_slider_val}",
                                oninput: on_vol_input,
                                onchange: on_vol_change.clone(),
                            }

                            PlayerTimeAndChapter {
                                scrub_frac,
                                is_live,
                                controls_shown,
                                ui_lang: ui_lang.clone(),
                            }

                            div { style: "margin-left: auto;" }

                            if !cap_list.is_empty() {
                                button {
                                    class: if selected_caption().is_some() { "ctrl-btn active" } else { "ctrl-btn" },
                                    r#type: "button",
                                    title: tr(&ui_lang, "Subtitles/closed captions (c)"),
                                    onclick: move |_| {
                                        let (pref, ui_l, content_l) = {
                                            let s = nav.settings.peek();
                                            (
                                                s.captions_lang.clone(),
                                                s.ui_language.clone(),
                                                s.language.clone(),
                                            )
                                        };
                                        toggle_captions(
                                            &caption_urls.peek(),
                                            &pref,
                                            &ui_l,
                                            &content_l,
                                            selected_caption,
                                            last_caption,
                                        );
                                    },
                                    IconCaptions { size: 18 }
                                }
                            }

                            button {
                                class: if show_player_settings() { "ctrl-btn active" } else { "ctrl-btn" },
                                r#type: "button",
                                title: tr(&ui_lang, "Settings"),
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    let next = !*show_player_settings.peek();
                                    show_player_settings.set(next);
                                },
                                IconSettings { size: 18 }
                            }

                            if cfg!(any(feature = "desktop", target_os = "android", target_os = "ios")) {
                                button {
                                    class: if is_pip { "ctrl-btn active" } else { "ctrl-btn" },
                                    r#type: "button",
                                    title: tr(&ui_lang, if is_pip { "Exit floating PiP window" } else { "Floating PiP window" }),
                                    onclick: {
                                        let store = ctx.store.clone();
                                        move |_| {
                                            let next = !*player.pip_window.peek();
                                            if next && *player.is_fullscreen.peek() {
                                                player.is_fullscreen.set(false);
                                                set_native_fullscreen(false);
                                            }
                                            player.pip_window.set(next);
                                            let st = store.settings_snapshot();
                                            set_pip_window(next, Some((st.window_width, st.window_height)));
                                        }
                                    },
                                    IconPipWindow { size: 18 }
                                }
                            }

                            button {
                                class: "ctrl-btn mobile-hide-ctrl",
                                r#type: "button",
                                title: tr(&ui_lang, "Miniplayer (i)"),
                                onclick: move |_| {
                                    if *player.is_fullscreen.peek() {
                                        player.is_fullscreen.set(false);
                                        set_native_fullscreen(false);
                                    }
                                    player.force_mini.set(false);
                                    nav.minimize_to_previous_or_home();
                                },
                                IconMiniPlayer { size: 18 }
                            }

                            button {
                                class: if *player.theater.read() { "ctrl-btn active desktop-theater-btn" } else { "ctrl-btn desktop-theater-btn" },
                                r#type: "button",
                                title: tr(&ui_lang, "Theater mode (t)"),
                                onclick: {
                                    let store = ctx.store.clone();
                                    move |_| {
                                        let next_t = !*player.theater.peek();
                                        player.theater.set(next_t);
                                        if let Ok(s) = store.update_settings(|s| s.theater_mode = next_t) {
                                            nav.settings.set((*s).clone());
                                        }
                                    }
                                },
                                IconTheater { size: 18 }
                            }

                            button {
                                class: if is_fullscreen { "ctrl-btn active" } else { "ctrl-btn" },
                                r#type: "button",
                                title: tr(&ui_lang, "Fullscreen (f)"),
                                onclick: {
                                    let ctx_fs = ctx.clone();
                                    move |_| toggle_fullscreen(&ctx_fs, player)
                                },
                                if is_fullscreen {
                                    IconFullscreenExit { size: 18 }
                                } else {
                                    IconFullscreen { size: 18 }
                                }
                            }
                        }
                    }
                }
            }

            if is_mini {
                MiniProgressOverlay {}
                div { class: "mini-transport",
                    button {
                        class: "ctrl-btn mini-desktop-only",
                        r#type: "button",
                        title: tr(&ui_lang, "Previous"),
                        disabled: !has_prev && !is_playing_past_start(),
                        onclick: move |_| {
                            let was_mini = *player.force_mini.peek();
                            if let Some(prev) = player.step_prev()
                                && matches!(nav.current(), Route::Watch { .. })
                            {
                                if was_mini {
                                    player.force_mini.set(true);
                                    player.keep_mini_once.set(true);
                                }
                                let prev_pl = player
                                    .active
                                    .peek()
                                    .as_ref()
                                    .and_then(|a| a.playlist_id.clone());
                                nav.navigate(Route::Watch {
                                    video_id: prev.id,
                                    playlist_id: prev_pl,
                                    start_secs: None,
                                });
                            }
                        },
                        IconPrev { size: 18 }
                    }
                    button {
                        class: "ctrl-btn",
                        r#type: "button",
                        title: tr(&ui_lang, if is_playing { "Pause" } else { "Play" }),
                        onclick: move |_| {
                            let _ = document::eval("window.__ytPlayPause && window.__ytPlayPause();");
                        },
                        if is_playing {
                            IconPause { size: 18 }
                        } else {
                            IconPlay { size: 18 }
                        }
                    }
                    button {
                        class: "ctrl-btn mini-mobile-close",
                        r#type: "button",
                        title: tr(&ui_lang, "Close"),
                        onclick: {
                            let store = ctx.store.clone();
                            move |_| {
                                if *player.is_fullscreen.peek() {
                                    player.is_fullscreen.set(false);
                                    set_native_fullscreen(false);
                                }
                                if *player.pip_window.peek() {
                                    player.pip_window.set(false);
                                    let st = store.settings_snapshot();
                                    set_pip_window(false, Some((st.window_width, st.window_height)));
                                }
                                player.close();
                            }
                        },
                        IconClose { size: 17 }
                    }
                    button {
                        class: "ctrl-btn mini-desktop-only",
                        r#type: "button",
                        title: tr(&ui_lang, "Next"),
                        disabled: !has_next,
                        onclick: move |_| {
                            let was_mini = *player.force_mini.peek();
                            let hide_shorts = nav.settings.peek().hide_shorts;
                            if let Some(next) = player.advance_next(true, hide_shorts)
                                && matches!(nav.current(), Route::Watch { .. })
                            {
                                if was_mini {
                                    player.force_mini.set(true);
                                    player.keep_mini_once.set(true);
                                }
                                let next_pl = player
                                    .active
                                    .peek()
                                    .as_ref()
                                    .and_then(|a| a.playlist_id.clone());
                                nav.navigate(Route::Watch {
                                    video_id: next.id,
                                    playlist_id: next_pl,
                                    start_secs: None,
                                });
                            }
                        },
                        IconNext { size: 18 }
                    }
                    MiniTimeLabel {
                        is_live,
                        ui_lang: ui_lang.clone(),
                        scrub_frac,
                    }
                    button {
                        class: "ctrl-btn mini-desktop-only",
                        r#type: "button",
                        title: tr(&ui_lang, if is_muted || sb_muted_active() || volume() <= 1.0 { "Unmute" } else { "Mute" }),
                        onclick: {
                            let ctx_m = ctx.clone();
                            move |_| {
                                toggle_mute(&ctx_m, nav, player, volume, sb_muted_active);
                            }
                        },
                        if is_muted || sb_muted_active() || volume() <= 1.0 {
                            IconVolumeMute { size: 18 }
                        } else {
                            IconVolumeHigh { size: 18 }
                        }
                    }
                    input {
                        r#type: "range",
                        class: "mini-vol-slider mini-desktop-only",
                        min: "0",
                        max: "100",
                        value: "{vol_slider_val}",
                        title: tr(&ui_lang, "Volume"),
                        oninput: on_vol_input,
                        onchange: on_vol_change,
                    }
                    button {
                        class: "ctrl-btn mini-desktop-only",
                        r#type: "button",
                        title: tr(&ui_lang, "Expand"),
                        onclick: move |_| {
                            player.force_mini.set(false);
                            let target = player
                                .active
                                .peek()
                                .as_ref()
                                .map(|a| (a.video.id.clone(), a.playlist_id.clone()));
                            if let Some((vid, pl)) = target {
                                nav.navigate(Route::Watch {
                                    video_id: vid,
                                    playlist_id: pl,
                                    start_secs: None,
                                });
                            }
                        },
                        IconTheater { size: 17 }
                    }
                }
            }
        }
        ShortcutsModal { ui_lang: ui_lang.clone() }
    }
}

type SbBarEntry = (String, f64, f64, u32, &'static str);

fn ensure_storyboard_registered(
    proxy: &yt_proxy::StreamProxy,
    player: PlayerState,
    mut storyboard_sheets: Signal<Vec<String>>,
    mut storyboard_registered: Signal<bool>,
) {
    if *storyboard_registered.peek() {
        return;
    }
    let stream_opt = player.active.peek().as_ref().and_then(|a| a.stream.clone());
    let Some(s) = stream_opt else {
        return;
    };
    storyboard_registered.set(true);
    if s.storyboard.is_some() {
        storyboard_sheets.set(register_storyboard_sheets(proxy, &s));
    }
}

#[component]
fn PlayerSeekBar(
    mut seek_el: Signal<Option<Rc<MountedData>>>,
    mut seek_rect: Signal<(f64, f64)>,
    buffered_secs: Signal<f64>,
    scrub_frac: Signal<Option<f64>>,
    mut hover_frac: Signal<Option<f64>>,
    storyboard_sheets: Signal<Vec<String>>,
    storyboard_registered: Signal<bool>,
    heatmap_path: Signal<Option<String>>,
    sb_bars: Memo<Vec<SbBarEntry>>,
    chapter_ticks: Memo<Vec<(String, f64, String)>>,
    controls_shown: bool,
) -> Element {
    let ctx = use_context::<AppContext>();
    let player = use_context::<PlayerState>();
    let scrub_val = scrub_frac();
    let hover_val = hover_frac();
    let active_ui = controls_shown || scrub_val.is_some() || hover_val.is_some();
    let cur = if active_ui {
        (player.current_time)()
    } else {
        *player.current_time.peek()
    };
    let dur = if active_ui {
        (player.duration)()
    } else {
        *player.duration.peek()
    };
    let buf_s = if active_ui {
        buffered_secs()
    } else {
        *buffered_secs.peek()
    };
    let pct = if dur > 0.0 {
        ((cur / dur) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let buf_pct = if dur > 0.0 {
        ((buf_s / dur) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let display_pct = scrub_val
        .map(|f| (f * 100.0).clamp(0.0, 100.0))
        .unwrap_or(pct);
    let hm_path = if active_ui {
        heatmap_path.read().clone()
    } else {
        heatmap_path.peek().clone()
    };
    let storyboard_tooltip = hover_val.and_then(|frac| {
        if dur <= 0.0 {
            return None;
        }
        let sb_sheets = storyboard_sheets.read();
        let active_guard = player.active.read();
        let active_ref = active_guard.as_ref();
        let active_watch = active_ref.and_then(|a| a.watch.as_ref());
        let active_sb = active_ref
            .and_then(|a| a.stream.as_ref())
            .and_then(|s| s.storyboard.as_ref());
        let hover_secs = (frac * dur).clamp(0.0, dur);
        let ts = format_duration(hover_secs.round() as u64);
        let ch = active_chapter_title(active_watch, hover_secs).map(str::to_string);
        let tip_pct = (frac * 100.0).clamp(8.0, 92.0);
        let sprite = active_sb.and_then(|sb| {
            if sb_sheets.is_empty() {
                return None;
            }
            let (raw_url, col, row) = sb.frame_at(hover_secs, dur)?;
            let sheet_idx = (0..sb_sheets.len())
                .find(|idx| sb.url_template.replace("$M", &idx.to_string()) == raw_url)
                .unwrap_or(0);
            let proxy_url = sb_sheets.get(sheet_idx)?.clone();
            let (disp_w, disp_h) = if sb.width > 0 && sb.height > 0 {
                if sb.width > 180 {
                    let h = (sb.height as f64 * 160.0 / sb.width as f64).round() as u32;
                    (160, h.max(1))
                } else {
                    (sb.width, sb.height)
                }
            } else {
                (160, 90)
            };
            let bg_w = disp_w * sb.cols;
            let pos_x = col * disp_w;
            let pos_y = row * disp_h;
            Some((proxy_url, disp_w, disp_h, bg_w, pos_x, pos_y))
        });
        Some((tip_pct, ts, ch, sprite))
    });
    let bars = sb_bars();
    let ticks = chapter_ticks();

    rsx! {
        div {
            id: "yt-seek-wrap",
            class: if scrub_val.is_some() { "seek-wrap scrubbing" } else { "seek-wrap" },
            onmounted: move |e| {
                let data = e.data();
                seek_el.set(Some(data.clone()));
                spawn(async move {
                    if let Ok(r) = data.get_client_rect().await {
                        seek_rect.set((r.origin.x, r.size.width));
                    }
                });
            },
            onmouseenter: {
                let proxy = ctx.proxy.clone();
                move |_| {
                    ensure_storyboard_registered(
                        &proxy,
                        player,
                        storyboard_sheets,
                        storyboard_registered,
                    );
                    if let Some(el) = seek_el.peek().clone() {
                        spawn(async move {
                            if let Ok(r) = el.get_client_rect().await {
                                seek_rect.set((r.origin.x, r.size.width));
                            }
                        });
                    }
                }
            },
            onmousedown: {
                let proxy = ctx.proxy.clone();
                move |_| {
                    ensure_storyboard_registered(
                        &proxy,
                        player,
                        storyboard_sheets,
                        storyboard_registered,
                    );
                }
            },
            onpointerdown: {
                let proxy = ctx.proxy.clone();
                move |e: PointerEvent| {
                    e.stop_propagation();
                    ensure_storyboard_registered(
                        &proxy,
                        player,
                        storyboard_sheets,
                        storyboard_registered,
                    );
                    let is_primary = e.pointer_type() != "mouse"
                        || e.trigger_button() == Some(MouseButton::Primary);
                    if is_primary {
                        let cx = e.client_coordinates().x;
                        let _ = document::eval(&format!(
                            "window.__ytStartScrub && window.__ytStartScrub({cx});"
                        ));
                    }
                }
            },
            onmousemove: move |e: MouseEvent| {
                let (left_x, width) = *seek_rect.peek();
                let client_x = e.client_coordinates().x;
                if width > 1.0 {
                    let frac = ((client_x - left_x) / width).clamp(0.0, 1.0);
                    hover_frac.set(Some(frac));
                } else if let Some(el) = seek_el.peek().clone() {
                    spawn(async move {
                        if let Ok(r) = el.get_client_rect().await
                            && r.size.width > 1.0
                        {
                            seek_rect.set((r.origin.x, r.size.width));
                            let frac = ((client_x - r.origin.x) / r.size.width).clamp(0.0, 1.0);
                            hover_frac.set(Some(frac));
                        }
                    });
                }
            },
            onmouseleave: move |_| {
                if scrub_frac.peek().is_none() {
                    hover_frac.set(None);
                }
            },

            if let Some((tip_pct, ts, ch, sprite)) = storyboard_tooltip {
                div {
                    class: "storyboard-preview",
                    style: "display: block; left: {tip_pct:.2}%;",
                    if let Some((proxy_url, disp_w, disp_h, bg_w, pos_x, pos_y)) = sprite {
                        div {
                            style: "width: {disp_w}px; height: {disp_h}px; background-image: url('{proxy_url}'); background-size: {bg_w}px auto; background-position: -{pos_x}px -{pos_y}px; background-repeat: no-repeat;",
                        }
                    }
                    div { class: "storyboard-time",
                        if let Some(ch_title) = ch {
                            "{ts} · {ch_title}"
                        } else {
                            "{ts}"
                        }
                    }
                }
            }

            if let Some(ref d_path) = hm_path {
                svg {
                    class: "heatmap-svg",
                    view_box: "0 0 1000 32",
                    preserve_aspect_ratio: "none",
                    path {
                        d: "{d_path}",
                        fill: "rgba(255, 255, 255, 0.35)",
                    }
                }
            }

            div { class: "seek-track",
                div { class: "seek-buffered", style: "width: {buf_pct:.2}%;" }
                div { class: "seek-fill", style: "width: {display_pct:.2}%;" }

                for (seg_key, left, width, color, name) in bars {
                    div {
                        key: "{seg_key}",
                        class: "sb-seg",
                        title: "{name}",
                        style: "left: {left:.2}%; width: {width:.2}%; background: #{color:06x};",
                    }
                }

                for (ch_key, left, ch_title) in ticks {
                    div {
                        key: "{ch_key}",
                        class: "chapter-tick",
                        title: "{ch_title}",
                        style: "left: {left:.2}%;",
                    }
                }

                div { class: "seek-thumb", style: "left: {display_pct:.2}%;" }
            }
        }
    }
}

#[component]
fn PlayerTimeAndChapter(
    scrub_frac: Signal<Option<f64>>,
    is_live: bool,
    controls_shown: bool,
    ui_lang: String,
) -> Element {
    let player = use_context::<PlayerState>();
    let scrub_val = scrub_frac();
    let active_ui = controls_shown || scrub_val.is_some();
    let cur = if active_ui {
        (player.current_time)()
    } else {
        *player.current_time.peek()
    };
    let dur = if active_ui {
        (player.duration)()
    } else {
        *player.duration.peek()
    };
    let display_cur = scrub_val
        .filter(|_| dur > 0.0)
        .map(|f| f * dur)
        .unwrap_or(cur);
    let current_chapter = {
        let active_guard = if active_ui {
            player.active.read()
        } else {
            player.active.peek()
        };
        let active_watch = active_guard.as_ref().and_then(|a| a.watch.as_ref());
        active_chapter_title(active_watch, display_cur).map(str::to_string)
    };

    if is_live {
        let at_live_edge = dur <= 0.0 || (dur - display_cur) <= 15.0;
        let behind_label = if at_live_edge {
            "LIVE".to_string()
        } else {
            format!(
                "-{} · LIVE",
                format_duration((dur - display_cur).max(0.0) as u64)
            )
        };
        return rsx! {
            span { class: "time-label",
                button {
                    class: if at_live_edge { "live-edge-btn" } else { "live-edge-btn is-behind" },
                    r#type: "button",
                    title: if at_live_edge { tr(&ui_lang, "Live") } else { tr(&ui_lang, "Jump to latest") },
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        let _ = document::eval("window.__ytJumpToLive && window.__ytJumpToLive();");
                    },
                    span { class: "live-edge-dot" }
                    span { "{behind_label}" }
                }
                if let Some(ch_title) = current_chapter {
                    span { class: "chapter-pill", style: "opacity: 0.85;", title: "{ch_title}", "· {ch_title}" }
                }
            }
        };
    }

    let time_label_text = format!(
        "{} / {}",
        format_duration(display_cur.max(0.0) as u64),
        format_duration(dur.max(0.0) as u64)
    );

    rsx! {
        span { class: "time-label",
            "{time_label_text}"
            if let Some(ch_title) = current_chapter {
                span { class: "chapter-pill", style: "margin-left: 8px; opacity: 0.85;", title: "{ch_title}", "· {ch_title}" }
            }
        }
    }
}

#[component]
fn ShortsProgressOverlay() -> Element {
    let player = use_context::<PlayerState>();
    let cur = (player.current_time)();
    let dur = (player.duration)();
    let pct = if dur > 0.0 {
        ((cur / dur) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    rsx! {
        div {
            id: "yt-shorts-progress",
            class: "shorts-progress-bar",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                let d = *player.duration.peek();
                if d <= 0.0 {
                    return;
                }
                let client_x = e.client_coordinates().x;
                let _ = document::eval(&format!(
                    "const el = document.getElementById('yt-shorts-progress'); if (el) {{ const r = el.getBoundingClientRect(); if (r.width > 1) {{ const f = Math.max(0, Math.min(1, ({client_x} - r.left) / r.width)); window.__ytSeek && window.__ytSeek(f * {d}); }} }}"
                ));
            },
            div { class: "shorts-progress-fill", style: "width: {pct:.2}%;" }
        }
    }
}

#[component]
fn MiniProgressOverlay() -> Element {
    let player = use_context::<PlayerState>();
    let cur = (player.current_time)();
    let dur = (player.duration)();
    let pct = if dur > 0.0 {
        ((cur / dur) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    rsx! {
        div {
            id: "yt-mini-progress",
            class: "mini-progress-bar",
            onclick: move |e: MouseEvent| {
                let d = *player.duration.peek();
                if d <= 0.0 {
                    return;
                }
                let client_x = e.client_coordinates().x;
                let _ = document::eval(&format!(
                    "const el = document.getElementById('yt-mini-progress'); if (el) {{ const r = el.getBoundingClientRect(); if (r.width > 1) {{ const f = Math.max(0, Math.min(1, ({client_x} - r.left) / r.width)); window.__ytSeek && window.__ytSeek(f * {d}); }} }}"
                ));
            },
            div { class: "mini-progress-fill", style: "width: {pct:.2}%;" }
        }
    }
}

#[component]
fn MiniTimeLabel(is_live: bool, ui_lang: String, scrub_frac: Signal<Option<f64>>) -> Element {
    let player = use_context::<PlayerState>();
    let cur = (player.current_time)();
    let dur = (player.duration)();
    let display_cur = scrub_frac()
        .filter(|_| dur > 0.0)
        .map(|f| f * dur)
        .unwrap_or(cur);
    if is_live {
        let at_live_edge = dur <= 0.0 || (dur - display_cur) <= 15.0;
        let behind_label = if at_live_edge {
            "LIVE".to_string()
        } else {
            format!(
                "-{} · LIVE",
                format_duration((dur - display_cur).max(0.0) as u64)
            )
        };
        return rsx! {
            button {
                class: if at_live_edge { "live-edge-btn mini-desktop-only" } else { "live-edge-btn is-behind mini-desktop-only" },
                r#type: "button",
                title: if at_live_edge { tr(&ui_lang, "Live") } else { tr(&ui_lang, "Jump to latest") },
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    let _ = document::eval("window.__ytJumpToLive && window.__ytJumpToLive();");
                },
                span { class: "live-edge-dot" }
                span { "{behind_label}" }
            }
        };
    }
    let time_label_text = format!(
        "{} / {}",
        format_duration(display_cur.max(0.0) as u64),
        format_duration(dur.max(0.0) as u64)
    );
    rsx! {
        span { class: "mini-time mini-desktop-only", "{time_label_text}" }
    }
}

#[component]
fn ManualSponsorSkipButton(
    is_offline: bool,
    sponsorblock_enabled: bool,
    sb_server: String,
    sb_user_id: String,
    sb_vote_seq: Signal<u64>,
    sb_vote_status: Signal<Option<(u64, String, String)>>,
    ui_lang: String,
) -> Element {
    if !sponsorblock_enabled || is_offline {
        return rsx! {};
    }
    let ctx = use_context::<AppContext>();
    let nav = use_context::<NavState>();
    let mut player = use_context::<PlayerState>();
    let cur = (player.current_time)();
    let manual_sb_seg = {
        let settings_guard = nav.settings.read();
        let active_guard = player.active.read();
        active_guard.as_ref().and_then(|a| {
            let skip_seg = a.segments.iter().find_map(|seg| {
                if seg.action == "poi" || seg.action == "full" {
                    return None;
                }
                let act = settings_guard
                    .sb_actions
                    .get(&seg.category)
                    .map(String::as_str)
                    .unwrap_or("show");
                if act == "show" && cur >= seg.start && cur < seg.end - 0.15 {
                    Some((
                        seg.uuid.clone(),
                        format!("{} {}", tr(&ui_lang, "Skip"), sponsor_category_name(&seg.category)),
                        seg.end,
                    ))
                } else {
                    None
                }
            });
            skip_seg.or_else(|| {
                a.segments.iter().find_map(|seg| {
                    if seg.action != "poi" || seg.start <= 0.5 || cur + 1.5 >= seg.start {
                        return None;
                    }
                    let act = settings_guard
                        .sb_actions
                        .get(&seg.category)
                        .map(String::as_str)
                        .unwrap_or("show");
                    if act != "off" {
                        Some((
                            seg.uuid.clone(),
                            tr(&ui_lang, "Jump to Highlight").to_string(),
                            seg.start,
                        ))
                    } else {
                        None
                    }
                })
            })
        })
    };
    let Some((sb_uuid, btn_label, target_secs)) = manual_sb_seg else {
        return rsx! {};
    };
    rsx! {
        div {
            class: "sb-manual-skip",
            style: "display: inline-flex; align-items: center; gap: 8px;",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            button {
                class: "sb-skip-btn",
                r#type: "button",
                onclick: move |_| player.request_seek(target_secs),
                "{btn_label}"
            }
            if !sb_uuid.is_empty() {
                div { class: "sb-vote-row",
                    button {
                        class: "ctrl-btn",
                        style: "min-width: 22px; height: 22px; padding: 0;",
                        r#type: "button",
                        title: tr(&ui_lang, "Upvote"),
                        onclick: {
                            let srv = ctx.services.clone();
                            let srv_url = sb_server.clone();
                            let uid = sb_user_id.clone();
                            let u = sb_uuid.clone();
                            let lang = ui_lang.clone();
                            move |_| {
                                trigger_sb_vote(
                                    srv.clone(),
                                    srv_url.clone(),
                                    u.clone(),
                                    uid.clone(),
                                    true,
                                    sb_vote_seq,
                                    sb_vote_status,
                                    lang.clone(),
                                );
                            }
                        },
                        IconThumbUp { size: 13 }
                    }
                    button {
                        class: "ctrl-btn",
                        style: "min-width: 22px; height: 22px; padding: 0;",
                        r#type: "button",
                        title: tr(&ui_lang, "Downvote"),
                        onclick: {
                            let srv = ctx.services.clone();
                            let srv_url = sb_server.clone();
                            let uid = sb_user_id.clone();
                            let u = sb_uuid.clone();
                            let lang = ui_lang.clone();
                            move |_| {
                                trigger_sb_vote(
                                    srv.clone(),
                                    srv_url.clone(),
                                    u.clone(),
                                    uid.clone(),
                                    false,
                                    sb_vote_seq,
                                    sb_vote_status,
                                    lang.clone(),
                                );
                            }
                        },
                        IconThumbDown { size: 13 }
                    }
                    if let Some((_, ref vote_u, ref msg)) = sb_vote_status()
                        && vote_u == &sb_uuid
                    {
                        span { style: "font-size: 0.6875rem; opacity: 0.9;", "{msg}" }
                    }
                }
            }
        }
    }
}

#[component]
fn PlayerStatsOverlay(
    active_vid_id: String,
    buffered_secs: Signal<f64>,
    playback_stats: Signal<Option<(String, String, String)>>,
    actual_video_res: Signal<(u32, u32)>,
    selected_speed: Signal<f64>,
    volume: Signal<f64>,
    is_muted: bool,
    ui_lang: String,
) -> Element {
    let mut player = use_context::<PlayerState>();
    let cur = (player.current_time)();
    let buf_s = buffered_secs();
    let (mode_str, target_res_str, codec_str) = playback_stats().unwrap_or_else(|| {
        ("Unknown".into(), "Unknown".into(), "Unknown".into())
    });
    let (vw, vh) = actual_video_res();
    let res_str = if vw > 0 && vh > 0 {
        let actual = format!("{vw}x{vh}");
        if target_res_str.is_empty()
            || target_res_str == "Unknown"
            || target_res_str == "Local"
            || target_res_str == "Audio Only"
            || target_res_str == tr(&ui_lang, "Auto")
            || target_res_str == actual
        {
            actual
        } else {
            format!("{actual} ({target_res_str})")
        }
    } else {
        target_res_str
    };
    let buf_ahead = (buf_s - cur).max(0.0);
    let is_live = player.active.read().as_ref().is_some_and(active_is_live);
    let spd = if is_live { 1.0 } else { selected_speed() };
    let vol_now = if is_muted { 0.0 } else { volume() };
    rsx! {
        div {
            id: "yt-stats-overlay",
            class: "stats-overlay",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            div { style: "display: flex; align-items: center; justify-content: space-between; gap: 0.75rem; margin-bottom: 0.375rem; font-weight: 700;",
                span { {tr(&ui_lang, "Stats for nerds")} }
                button {
                    class: "ctrl-btn",
                    style: "min-width: 22px; height: 22px; padding: 0;",
                    r#type: "button",
                    title: tr(&ui_lang, "Close"),
                    onclick: move |_| player.show_stats.set(false),
                    IconClose { size: 14 }
                }
            }
            div { {format!("{}: {active_vid_id}", tr(&ui_lang, "Video ID"))} }
            div { {format!("{}: {mode_str}", tr(&ui_lang, "Stream"))} }
            div { {format!("{}: {res_str}", tr(&ui_lang, "Resolution"))} }
            div { {format!("{}: {codec_str}", tr(&ui_lang, "Codecs"))} }
            div { {format!("{}: {spd}x · {}: {vol_now:.0}%", tr(&ui_lang, "Speed"), tr(&ui_lang, "Volume"))} }
            div { {format!("{}: {buf_ahead:.1}s", tr(&ui_lang, "Buffer Health"))} }
        }
    }
}

#[component]
fn ShortcutsModal(ui_lang: String) -> Element {
    let mut player = use_context::<PlayerState>();
    let mut mounted = use_signal(|| *player.show_shortcuts.peek());
    let mut close_seq = use_signal(|| 0u64);

    use_effect(move || {
        let open = (player.show_shortcuts)();
        let next_seq = *close_seq.peek() + 1;
        close_seq.set(next_seq);
        if open {
            mounted.set(true);
        } else if *mounted.peek() {
            spawn(async move {
                tokio::time::sleep(Duration::from_millis(165)).await;
                if *close_seq.peek() == next_seq && !*player.show_shortcuts.peek() {
                    mounted.set(false);
                }
            });
        }
    });

    let open = (player.show_shortcuts)();
    if !mounted() && !open {
        return rsx! {};
    }
    let closing = !open;
    rsx! {
        div {
            class: if closing { "modal-backdrop is-closing" } else { "modal-backdrop" },
            onclick: move |_| {
                if !closing {
                    player.show_shortcuts.set(false);
                }
            },
            div {
                class: "modal-dialog",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                div { class: "modal-header",
                    h3 { {tr(&ui_lang, "Keyboard shortcuts")} }
                    button {
                        class: "icon-btn",
                        r#type: "button",
                        title: tr(&ui_lang, "Close"),
                        onclick: move |_| {
                            if !closing {
                                player.show_shortcuts.set(false);
                            }
                        },
                        IconClose { size: 18 }
                    }
                }
                div { class: "shortcuts-grid",
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {format!("{} / {}", tr(&ui_lang, "Play"), tr(&ui_lang, "Pause"))} } strong { "Space / K" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Seek -10s / +10s")} } strong { "J / L" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Seek -5s / +5s")} } strong { "Left / Right" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Volume Up / Down")} } strong { "Up / Down" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Mute")} } strong { "M" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Fullscreen (f)")} } strong { "F / F11" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Theater mode (t)")} } strong { "T" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Miniplayer (i)")} } strong { "I" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Captions")} } strong { "C" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Frame step")} } strong { ", / ." } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Slower / Faster speed")} } strong { "< / >" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { "0%..90%" } strong { "0..9" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Previous / Next track")} } strong { "Shift+P / N" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Search")} } strong { "/" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Keyboard shortcuts")} } strong { "?" } }
                    div { style: "display: flex; justify-content: space-between; gap: 0.5rem;", span { {tr(&ui_lang, "Close")} } strong { "Esc" } }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::build_playback_script;

    #[test]
    fn playback_script_has_valid_js_tokens() {
        for is_hls in [true, false] {
            for is_live in [true, false] {
                let script = build_playback_script(
                    1,
                    r#""dQw4w9WgXcQ""#,
                    r#""http://127.0.0.1:8080/stream""#,
                    "null",
                    is_hls,
                    is_live,
                    false,
                    r#""http://127.0.0.1:8080/hls.js""#,
                    "[]",
                    0.0,
                    1.0,
                    1.0,
                    false,
                    -1,
                );
                assert!(!script.contains("let mut "));
                assert!(!script.contains("{{"));
                assert!(!script.contains("}}"));
                assert!(script.contains("let wasPaused = false;"));
                assert!(script.contains("window.__ytJumpToLive = jumpToLive;"));
                assert!(script.contains("liveSyncDurationCount"));
                assert!(script.contains("effectiveSpeed"));
                assert!(script.contains("evaluateSbMute"));
                assert!(script.contains("overrideSbMute"));
                assert!(script.contains("__ytTrackSwitchTime"));
                assert!(script.contains("s.remove()"));
                assert!(script.contains("ensureHls"));
                assert!(script.contains("hls.loadSource"));
                assert!(script.contains("audioEl.preload = 'metadata';"));
                assert!(script.contains("enableWorker: false,"));
                assert!(script.contains("backBufferLength: 12,"));
                assert!(script.contains("maxBufferLength: 15,"));
                assert!(script.contains("maxMaxBufferLength: 30,"));
                assert!(script.contains("maxBufferSize: 30 * 1000 * 1000,"));
                assert!(script.contains("abrEwmaDefaultEstimate: 5000000,"));
                assert!(script.contains("frontBufferFlushThreshold: 30,"));
                assert!(script.contains("let minGap = 500;"));
            }
        }
    }
}
