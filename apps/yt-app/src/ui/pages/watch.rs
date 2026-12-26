use crate::i18n::tr;
use crate::state::{AppContext, AuthState, NavState, OfflineEntryMeta, PlayerState, Route};
use crate::ui::icons::{
    IconBell, IconBookmark, IconCheck, IconChevronDown, IconClock, IconClose, IconCopy,
    IconDownload, IconExternalLink, IconPause, IconPlay, IconPlus, IconRepeat, IconRepeatOne,
    IconShare, IconShuffle, IconThumbDown, IconThumbUp, IconVerified,
};
use dioxus::prelude::*;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use yt_core::innertube::default_thumb;
use yt_core::json::{compact_number, format_duration};
use yt_core::{
    CaptionTrack, ChannelNotificationPref, Chapter, ChatMessage, ChatRole, Item, PlaylistItem,
    Transcript, VideoItem, fmt_class,
};
use yt_store::downloads::{DownloadJobSnapshot, DownloadRequest, DownloadStatus};
use yt_store::is_filtered;

fn related_dedup_key(it: &Item) -> Option<String> {
    match it {
        Item::Video(v) => Some(format!("v:{}", v.id)),
        Item::Playlist(p) => Some(format!("p:{}", p.id)),
        _ => None,
    }
}

const MAX_RELATED_ITEMS: usize = 120;

const CHAT_SCROLL_BIND_JS: &str = r#"(() => {
    window.__ytBindChatScroll = (el) => {
        if (!el || el.__ytChatScrollBound) return;
        el.__ytChatScrollBound = true;
        el.__ytLastScrollTop = el.scrollTop;
        el.__ytTouchY = null;
        el.addEventListener('wheel', (e) => {
            if (e.deltaY < 0) window.__ytChatUserScrolledUp = true;
        }, { passive: true });
        el.addEventListener('touchstart', (e) => {
            el.__ytTouchY = e.touches && e.touches[0] ? e.touches[0].clientY : null;
        }, { passive: true });
        el.addEventListener('touchmove', (e) => {
            const y = e.touches && e.touches[0] ? e.touches[0].clientY : null;
            if (y !== null && el.__ytTouchY !== null) {
                if (y > el.__ytTouchY + 2) {
                    window.__ytChatUserScrolledUp = true;
                } else if (y < el.__ytTouchY) {
                    el.__ytTouchY = y;
                }
            }
        }, { passive: true });
        el.addEventListener('pointerdown', (e) => {
            const r = el.getBoundingClientRect();
            if (el.clientWidth > 0 && (e.clientX - r.left) >= el.clientWidth) {
                window.__ytChatUserScrolledUp = true;
            }
        }, { passive: true });
        el.addEventListener('scroll', () => {
            const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
            if (el.scrollTop < (el.__ytLastScrollTop || 0) - 1 && dist > 10) {
                window.__ytChatUserScrolledUp = true;
            } else if (dist <= 60) {
                window.__ytChatUserScrolledUp = false;
                el.__ytLastScrollHeight = el.scrollHeight;
            }
            el.__ytLastScrollTop = el.scrollTop;
        }, { passive: true });
    };
    const el = document.querySelector('.chat-messages');
    if (el) window.__ytBindChatScroll(el);
})();"#;

const CHAT_SCROLL_RESET_JS: &str = r#"(() => {
    window.__ytChatUserScrolledUp = false;
    const el = document.querySelector('.chat-messages');
    if (el) {
        el.__ytLastScrollHeight = undefined;
        el.__ytLastScrollTop = 0;
    }
})();"#;

const CHAT_AUTO_SCROLL_JS: &str = r#"(() => {
    const el = document.querySelector('.chat-messages');
    if (!el) return;
    if (typeof window.__ytBindChatScroll === 'function') window.__ytBindChatScroll(el);
    const beforeH = el.__ytLastScrollHeight;
    requestAnimationFrame(() => {
        const cur = document.querySelector('.chat-messages');
        if (!cur || window.__ytChatUserScrolledUp) return;
        const dist = cur.scrollHeight - cur.scrollTop - cur.clientHeight;
        const addedH = beforeH === undefined ? 0 : Math.max(0, cur.scrollHeight - beforeH);
        if (beforeH === undefined || dist - addedH <= 90) {
            cur.scrollTop = cur.scrollHeight;
            cur.__ytLastScrollTop = cur.scrollTop;
        }
        cur.__ytLastScrollHeight = cur.scrollHeight;
    });
})();"#;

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
    if !yt_core::json::is_valid_video_id(video_id) {
        return true;
    }
    let low = err.trim().to_ascii_lowercase();
    low.contains("video is unavailable")
        || low.contains("video unavailable")
        || low.contains("private video")
        || low.contains("has been removed")
        || low.contains("invalid video id")
}

#[component]
fn ActiveChaptersPanel(chapters: Vec<Chapter>) -> Element {
    let nav = use_context::<NavState>();
    let mut player = use_context::<PlayerState>();
    let mut expanded = use_signal(|| false);
    let ui_lang = nav.settings.read().ui_language.clone();

    let starts: Vec<f64> = chapters.iter().map(|c| c.start).collect();
    let mut starts_sig = use_signal(|| starts.clone());
    if *starts_sig.peek() != starts {
        starts_sig.set(starts);
    }
    let active_idx = use_memo(move || {
        let now_secs = *player.current_time.read();
        starts_sig
            .read()
            .iter()
            .enumerate()
            .filter(|(_, start)| **start <= now_secs + 0.5)
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(i, _)| i)
    });
    let cur_active_idx = active_idx();

    let total = chapters.len();
    let show_all = expanded() || total <= 8;
    let (visible_start, visible_end) = if show_all {
        (0, total)
    } else if let Some(ai) = cur_active_idx
        && ai >= 8
    {
        let start = ai.saturating_sub(3).min(total - 8);
        (start, start + 8)
    } else {
        (0, 8)
    };

    rsx! {
        div { class: "panel-card",
            div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 0.5rem;",
                div { style: "font-weight: 700;", {format!("{} ({total})", tr(&ui_lang, "Chapters"))} }
                if total > 8 {
                    button {
                        class: "btn",
                        style: "padding: 0.1875rem 0.625rem; font-size: 0.75rem;",
                        r#type: "button",
                        onclick: move |_| expanded.set(!expanded()),
                        {if expanded() { tr(&ui_lang, "Show less") } else { tr(&ui_lang, "Show more") }}
                    }
                }
            }
            for (idx, ch) in chapters
                .iter()
                .enumerate()
                .skip(visible_start)
                .take(visible_end - visible_start)
            {
                {
                    let start = ch.start;
                    let ctitle = ch.title.clone();
                    let ts = format_duration(start as u64);
                    let is_active = cur_active_idx == Some(idx);
                    rsx! {
                        button {
                            class: if is_active { "chapter-row active" } else { "chapter-row" },
                            key: "ch-{idx}-{start}",
                            r#type: "button",
                            style: "align-items: center; gap: 0.625rem;",
                            onclick: move |_| player.request_seek(start),
                            if let Some(thumb) = ch.thumbnail.as_deref().filter(|t| !t.trim().is_empty()) {
                                img {
                                    src: "{thumb}",
                                    alt: "{ctitle}",
                                    loading: "lazy",
                                    decoding: "async",
                                    style: "width: 4rem; height: 2.25rem; object-fit: cover; border-radius: 0.25rem; flex-shrink: 0; background: var(--bg-card);",
                                }
                            }
                            span { style: "flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;", "{ctitle}" }
                            span { style: "color: var(--text-muted); flex-shrink: 0;", "{ts}" }
                        }
                    }
                }
            }
        }
    }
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

#[component]
fn TranscriptSidebarPanel(
    video_id: String,
    captions: Vec<CaptionTrack>,
    mut action_status: Signal<Option<(bool, String)>>,
) -> Element {
    let ctx = use_context::<AppContext>();
    let mut nav = use_context::<NavState>();
    let mut player = use_context::<PlayerState>();

    let mut prop_vid = use_signal(|| video_id.clone());
    let mut prop_captions = use_signal(|| captions.clone());
    let mut transcript_track_idx = use_signal(|| {
        let st = nav.settings.peek();
        pick_default_caption_track(&captions, &st.captions_lang, &st.ui_language)
    });
    let mut track_initialized_for = use_signal(|| (!captions.is_empty()).then(|| video_id.clone()));
    let mut transcript_tlang = use_signal(String::new);
    let mut transcript_filter = use_signal(String::new);
    let mut transcript_data = use_signal(|| None::<Transcript>);
    let mut transcript_loading = use_signal(|| false);
    let mut transcript_error = use_signal(|| None::<String>);
    let mut transcript_fetched_key = use_signal(|| None::<(String, usize, String, u64)>);
    let mut transcript_retry_tick = use_signal(|| 0u64);
    let mut auto_scroll = use_signal(|| true);
    let mut last_scrolled_cue = use_signal(|| None::<usize>);
    let mut visible_limit = use_signal(|| 120usize);
    let mut limit_reset_key = use_signal(|| (String::new(), 0usize, String::new(), String::new()));

    if *prop_vid.peek() != video_id {
        prop_vid.set(video_id.clone());
        let default_idx = {
            let st = nav.settings.peek();
            pick_default_caption_track(&captions, &st.captions_lang, &st.ui_language)
        };
        transcript_track_idx.set(default_idx);
        track_initialized_for.set((!captions.is_empty()).then(|| video_id.clone()));
        transcript_tlang.set(String::new());
        transcript_filter.set(String::new());
        transcript_data.set(None);
        transcript_error.set(None);
        transcript_fetched_key.set(None);
        last_scrolled_cue.set(None);
    }
    if *prop_captions.peek() != captions {
        prop_captions.set(captions.clone());
        if !captions.is_empty()
            && track_initialized_for.peek().as_deref() != Some(video_id.as_str())
        {
            let default_idx = {
                let st = nav.settings.peek();
                pick_default_caption_track(&captions, &st.captions_lang, &st.ui_language)
            };
            transcript_track_idx.set(default_idx);
            track_initialized_for.set(Some(video_id.clone()));
        }
    }

    let ctx_tr = ctx.clone();
    use_effect(move || {
        let vid_tr = prop_vid();
        let caps = prop_captions();
        let retry_tick = transcript_retry_tick();
        if caps.is_empty() {
            return;
        }
        let idx = transcript_track_idx().min(caps.len() - 1);
        let track = caps[idx].clone();
        let mut tlang = transcript_tlang();
        if !track.is_translatable && !tlang.is_empty() {
            tlang.clear();
            transcript_tlang.set(String::new());
        }
        let key = (vid_tr, idx, tlang.clone(), retry_tick);
        if transcript_fetched_key.peek().as_ref() == Some(&key) {
            return;
        }
        transcript_fetched_key.set(Some(key.clone()));
        transcript_loading.set(true);
        transcript_error.set(None);
        transcript_data.set(None);

        let yt = ctx_tr.yt.clone();
        spawn(async move {
            let tlang_opt = (!tlang.is_empty()).then_some(tlang.as_str());
            match yt.fetch_transcript(&track, tlang_opt).await {
                Ok(tr) => {
                    if transcript_fetched_key.peek().as_ref() == Some(&key) {
                        transcript_data.set(Some(tr));
                        transcript_loading.set(false);
                    }
                }
                Err(e) => {
                    if transcript_fetched_key.peek().as_ref() == Some(&key) {
                        transcript_error.set(Some(e.to_string()));
                        transcript_loading.set(false);
                    }
                }
            }
        });
    });

    let filtered_cues = use_memo(move || {
        let q = transcript_filter.read().trim().to_lowercase();
        let tr_guard = transcript_data.read();
        let Some(tr) = tr_guard.as_ref() else {
            return (0usize, std::rc::Rc::new(Vec::<(usize, u64, String)>::new()));
        };
        let mut items = Vec::new();
        for (i, c) in tr.cues.iter().enumerate() {
            if q.is_empty() || c.text.to_lowercase().contains(&q) {
                items.push((i, c.start_ms, c.text.clone()));
            }
        }
        (tr.cues.len(), std::rc::Rc::new(items))
    });

    let active_cue_idx = use_memo(move || {
        let now_ms = (*player.current_time.read() * 1000.0).max(0.0) as u64;
        let tr_guard = transcript_data.read();
        let tr = tr_guard.as_ref()?;
        find_active_cue_idx(&tr.cues, now_ms)
    });

    use_effect(move || {
        let cur_key = (
            prop_vid(),
            transcript_track_idx(),
            transcript_tlang(),
            transcript_filter(),
        );
        if *limit_reset_key.peek() != cur_key {
            limit_reset_key.set(cur_key);
            visible_limit.set(120);
        }
    });

    use_effect(move || {
        let cur_active = active_cue_idx();
        if let Some(active_i) = cur_active {
            let (_, cues) = filtered_cues();
            if let Some(pos) = cues.iter().position(|(i, _, _)| *i == active_i) {
                let cur_lim = *visible_limit.peek();
                if pos >= cur_lim {
                    visible_limit.set((pos + 40).max(cur_lim));
                }
            }
        }
        if *auto_scroll.read() && cur_active != *last_scrolled_cue.peek() {
            last_scrolled_cue.set(cur_active);
            if cur_active.is_some() {
                let _ = document::eval(
                    "requestAnimationFrame(() => { const box = document.querySelector('.transcript-cues'); const el = box && box.querySelector('.transcript-cue.active'); if (box && el) { const br = box.getBoundingClientRect(); const er = el.getBoundingClientRect(); const top = box.scrollTop + (er.top - br.top) - (box.clientHeight - el.offsetHeight) / 2; const behavior = (window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches) ? 'auto' : 'smooth'; box.scrollTo({ top: Math.max(0, top), behavior }); } });",
                );
            }
        }
    });

    let has_transcript_data = transcript_data.read().is_some();
    let q_empty = transcript_filter.read().trim().is_empty();
    let (total_cues, filtered) = filtered_cues();
    let cur_active_cue = active_cue_idx();
    let shown = (*visible_limit.read()).min(filtered.len());

    let match_count = filtered.len();
    let ui_lang = nav.settings.read().ui_language.clone();
    let cur_idx = transcript_track_idx().min(captions.len().saturating_sub(1));
    let cur_translatable = captions.get(cur_idx).is_some_and(|c| c.is_translatable);
    let pref_lang = nav.settings.read().language.clone();
    let mut tlang_choices: Vec<(String, String)> = vec![
        ("".into(), "Original".into()),
        ("en".into(), "English".into()),
        ("vi".into(), "Tiếng Việt".into()),
        ("ja".into(), "日本語".into()),
        ("ko".into(), "한국어".into()),
        ("zh-Hans".into(), "中文 (简体)".into()),
        ("zh-Hant".into(), "中文 (繁體)".into()),
        ("es".into(), "Español".into()),
        ("fr".into(), "Français".into()),
        ("de".into(), "Deutsch".into()),
        ("pt".into(), "Português".into()),
        ("ru".into(), "Русский".into()),
        ("th".into(), "ไทย".into()),
        ("id".into(), "Indonesia".into()),
    ];
    if !pref_lang.is_empty() && !tlang_choices.iter().any(|(c, _)| c == &pref_lang) {
        tlang_choices.push((pref_lang.clone(), pref_lang));
    }

    rsx! {
        div { class: "transcript-panel",
            div { class: "transcript-header", style: "flex-wrap: wrap;",
                select {
                    class: "select-ctrl",
                    style: "flex: 1; min-width: 6.875rem;",
                    value: "{cur_idx}",
                    onchange: move |e| {
                        if let Ok(idx) = e.value().parse::<usize>() {
                            transcript_track_idx.set(idx);
                        }
                    },
                    for (i, tr) in captions.iter().enumerate() {
                        option {
                            value: "{i}",
                            selected: i == cur_idx,
                            "{tr.name}"
                        }
                    }
                }
                if cur_translatable {
                    select {
                        class: "select-ctrl",
                        style: "min-width: 7.1875rem;",
                        title: tr(&ui_lang, "Translate"),
                        value: "{transcript_tlang()}",
                        onchange: move |e| transcript_tlang.set(e.value()),
                        for (code, label) in tlang_choices.into_iter() {
                            option {
                                value: "{code}",
                                selected: code == transcript_tlang(),
                                if code.is_empty() {
                                    {tr(&ui_lang, "Original")}
                                } else {
                                    "{label}"
                                }
                            }
                        }
                    }
                }
                label {
                    class: "card-sub",
                    style: "display: inline-flex; align-items: center; gap: 0.25rem; cursor: pointer; font-size: 0.75rem;",
                    input {
                        class: "toggle-switch",
                        r#type: "checkbox",
                        checked: auto_scroll(),
                        onchange: move |e| auto_scroll.set(e.checked()),
                    }
                    {tr(&ui_lang, "Auto-scroll")}
                }
                if has_transcript_data {
                    div { class: "row-gap", style: "gap: 0.25rem;",
                        button {
                            class: "btn",
                            style: "padding: 0.25rem 0.5rem; font-size: 0.75rem;",
                            r#type: "button",
                            onclick: {
                                let lang = ui_lang.clone();
                                move |_| {
                                    let plain = transcript_data
                                        .peek()
                                        .as_ref()
                                        .map(|tr_data| tr_data.to_plain_text());
                                    if let Some(plain) = plain {
                                        super::copy_to_clipboard(&plain);
                                        nav.show_toast(tr(&lang, "Copied transcript"), false);
                                    }
                                }
                            },
                            {tr(&ui_lang, "Copy All")}
                        }
                        button {
                            class: "btn",
                            style: "padding: 0.25rem 0.5rem; font-size: 0.75rem;",
                            r#type: "button",
                            onclick: {
                                let store = ctx.store.clone();
                                let vid = video_id.clone();
                                let u_lang = ui_lang.clone();
                                move |_| {
                                    let payload = transcript_data.peek().as_ref().map(|tr_data| {
                                        let lang = if tr_data.lang.is_empty() {
                                            "sub".to_string()
                                        } else {
                                            tr_data.lang.clone()
                                        };
                                        (lang, tr_data.to_vtt())
                                    });
                                    if let Some((lang, vtt)) = payload {
                                        let fname = format!("{vid}_{lang}.vtt");
                                        match store.export_to_file(&fname, vtt.as_bytes()) {
                                            Ok(path) => action_status.set(Some((false, format!("{} {}", tr(&u_lang, "Saved to"), path.display())))),
                                            Err(e) => action_status.set(Some((true, e))),
                                        }
                                    }
                                }
                            },
                            {tr(&ui_lang, "Export VTT")}
                        }
                        button {
                            class: "btn",
                            style: "padding: 0.25rem 0.5rem; font-size: 0.75rem;",
                            r#type: "button",
                            onclick: {
                                let store = ctx.store.clone();
                                let vid = video_id.clone();
                                let u_lang = ui_lang.clone();
                                move |_| {
                                    let payload = transcript_data.peek().as_ref().map(|tr_data| {
                                        let lang = if tr_data.lang.is_empty() {
                                            "sub".to_string()
                                        } else {
                                            tr_data.lang.clone()
                                        };
                                        (lang, tr_data.to_srt())
                                    });
                                    if let Some((lang, srt)) = payload {
                                        let fname = format!("{vid}_{lang}.srt");
                                        match store.export_to_file(&fname, srt.as_bytes()) {
                                            Ok(path) => action_status.set(Some((false, format!("{} {}", tr(&u_lang, "Saved to"), path.display())))),
                                            Err(e) => action_status.set(Some((true, e))),
                                        }
                                    }
                                }
                            },
                            {tr(&ui_lang, "Export SRT")}
                        }
                    }
                }
            }
            div { style: "padding: 0.5rem 0.625rem; border-bottom: 1px solid var(--border); display: flex; align-items: center; gap: 0.375rem;",
                input {
                    class: "text-input",
                    style: "flex: 1; min-width: 0;",
                    placeholder: tr(&ui_lang, "Filter transcript..."),
                    value: "{transcript_filter()}",
                    oninput: move |e| transcript_filter.set(e.value()),
                }
                if !q_empty {
                    span { class: "card-sub", style: "font-size: 0.75rem; white-space: nowrap;",
                        if match_count == 1 {
                            {format!("1 {}", tr(&ui_lang, "match"))}
                        } else {
                            {format!("{match_count} {}", tr(&ui_lang, "matches"))}
                        }
                    }
                    button {
                        class: "btn",
                        style: "padding: 0.25rem 0.5rem; font-size: 0.75rem;",
                        r#type: "button",
                        onclick: move |_| transcript_filter.set(String::new()),
                        {tr(&ui_lang, "Clear search")}
                    }
                }
            }
            div { class: "transcript-cues",
                if transcript_loading() {
                    div { class: "card-sub", {tr(&ui_lang, "Loading...")} }
                } else if let Some(err) = transcript_error() {
                    div { class: "card-sub", style: "color: var(--err-text);", "{err}" }
                    button {
                        class: "btn",
                        style: "margin-top: 0.5rem; align-self: flex-start;",
                        r#type: "button",
                        onclick: move |_| {
                            transcript_error.set(None);
                            let next = *transcript_retry_tick.peek() + 1;
                            transcript_retry_tick.set(next);
                        },
                        {tr(&ui_lang, "Retry")}
                    }
                } else if has_transcript_data {
                    if total_cues == 0 {
                        div { class: "card-sub", {tr(&ui_lang, "No transcript cues available.")} }
                    } else if filtered.is_empty() {
                        div { class: "card-sub", {tr(&ui_lang, "No matching cues.")} }
                    } else {
                        for (i, start_ms, cue_text) in filtered[..shown].iter() {
                            {
                                let i = *i;
                                let start_ms = *start_ms;
                                let active = cur_active_cue == Some(i);
                                let ts = format_duration(start_ms / 1000);
                                let seek_secs = start_ms as f64 / 1000.0;
                                rsx! {
                                    button {
                                        class: if active { "transcript-cue active" } else { "transcript-cue" },
                                        key: "cue-{i}-{start_ms}",
                                        r#type: "button",
                                        onclick: move |_| player.request_seek(seek_secs),
                                        span { class: "transcript-ts", "{ts}" }
                                        span { "{cue_text}" }
                                    }
                                }
                            }
                        }
                        if filtered.len() > shown {
                            div { class: "row-gap", style: "justify-content: center; padding: 0.5rem 0; gap: 0.5rem;",
                                button {
                                    class: "btn",
                                    style: "padding: 0.25rem 0.625rem; font-size: 0.75rem;",
                                    r#type: "button",
                                    onclick: move |_| {
                                        let next = (*visible_limit.peek()).saturating_add(120);
                                        visible_limit.set(next);
                                    },
                                    {tr(&ui_lang, "Show more")}
                                }
                                button {
                                    class: "btn",
                                    style: "padding: 0.25rem 0.625rem; font-size: 0.75rem;",
                                    r#type: "button",
                                    onclick: {
                                        let total = filtered.len();
                                        move |_| visible_limit.set(total)
                                    },
                                    {tr(&ui_lang, "Show all")}
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn fetch_owned_playlists(
    yt: yt_core::YtClient,
    cur_auth_ver: u64,
    mut remote_pl_auth_ver: Signal<u64>,
    mut remote_pl_loading: Signal<bool>,
    mut remote_playlists: Signal<Option<Result<Vec<PlaylistItem>, String>>>,
) {
    remote_pl_auth_ver.set(cur_auth_ver);
    remote_pl_loading.set(true);
    spawn(async move {
        let res = yt
            .remote_playlists_detailed()
            .await
            .map(|snap| snap.owned)
            .map_err(|e| e.to_string());
        if *remote_pl_auth_ver.peek() == cur_auth_ver {
            remote_playlists.set(Some(res));
            remote_pl_loading.set(false);
        }
    });
}

#[component]
pub fn WatchPage(
    video_id: String,
    playlist_id: Option<String>,
    start_secs: Option<f64>,
) -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();
    let mut player = use_context::<PlayerState>();

    let mut show_desc = use_signal(|| false);
    let mut show_playlist_menu = use_signal(|| false);
    let mut show_download_menu = use_signal(|| false);
    let mut show_share_menu = use_signal(|| false);
    let mut show_dl_formats = use_signal(|| false);
    let mut subscribed = use_signal(|| false);
    let mut notif_pref = use_signal(|| None::<ChannelNotificationPref>);
    let mut show_notif_menu = use_signal(|| false);
    let mut notif_busy = use_signal(|| false);
    let mut base_rating = use_signal(|| 0i8);
    let mut rating = use_signal(|| 0i8);
    let mut action_status = use_signal(|| None::<(bool, String)>);
    let mut wl_remote_saved = use_signal(|| None::<bool>);

    let mut new_pl_name = use_signal(String::new);
    let mut creating_pl = use_signal(|| false);
    let mut membership_playlists = use_signal(Vec::<(String, String)>::new);
    let mut remote_playlists = use_signal(|| None::<Result<Vec<PlaylistItem>, String>>);
    let mut remote_pl_loading = use_signal(|| false);
    let mut remote_pl_auth_ver = use_signal(|| 0u64);
    let mut remote_added_ids = use_signal(HashSet::<String>::new);

    let mut side_tab = use_signal(|| "related");
    let mut related_items = use_signal(Vec::<Item>::new);
    let mut related_cont = use_signal(|| None::<String>);
    let mut related_loading_more = use_signal(|| false);
    let mut related_error = use_signal(|| None::<String>);
    let mut inf_epoch = use_signal(|| 0u64);
    let mut inf_triggered = use_signal(|| None::<String>);

    let mut chat_mode_all = use_signal(|| false);
    let mut chat_messages = use_signal(Vec::<ChatMessage>::new);
    let mut chat_seen_ids = use_signal(HashSet::<String>::new);
    let mut chat_error = use_signal(|| None::<String>);
    let mut chat_send_error = use_signal(|| None::<String>);
    let mut chat_ended = use_signal(|| false);
    let mut chat_epoch = use_signal(|| 0u64);
    let mut chat_retry_tick = use_signal(|| 0u64);
    let mut chat_at_bottom = use_signal(|| true);
    let mut chat_scroll_eval_seq = use_signal(|| 0u64);
    let mut active_chat_key = use_signal(|| None::<(String, bool, bool, u64, u64)>);
    let mut chat_draft = use_signal(String::new);
    let mut chat_sending = use_signal(|| false);
    let mut chat_send_params = use_signal(|| None::<String>);

    let mut membership_loaded_for = use_signal(|| None::<(String, u64)>);
    let mut synced_watch_for = use_signal(|| None::<(String, u64)>);
    let mut last_auth_ver = use_signal(|| *auth.version.peek());
    let mut last_escape_tick = use_signal(|| *nav.escape_tick.peek());

    let mut dl_snapshot = use_signal(|| ctx.downloads.snapshot());
    let mut desc_source = use_signal(|| (String::new(), String::new()));

    let mut prop_start = use_signal(|| start_secs);
    if *prop_start.peek() != start_secs {
        prop_start.set(start_secs);
    }
    let mut last_applied_start = use_signal(|| None::<f64>);
    let mut last_retrigger_tick = use_signal(|| *nav.nav_retrigger_tick.peek());

    let alive = use_hook(|| Arc::new(AtomicBool::new(true)));
    let chat_cancel = use_hook(|| Arc::new(tokio::sync::Notify::new()));
    {
        let alive_drop = Arc::clone(&alive);
        let chat_cancel_drop = Arc::clone(&chat_cancel);
        use_drop(move || {
            alive_drop.store(false, Ordering::SeqCst);
            chat_cancel_drop.notify_waiters();
            crate::ui::shell::stop_infinite_observer("yt-inf-watch-related");
        });
    }

    use_effect(move || {
        let tick = *nav.escape_tick.read();
        if tick != *last_escape_tick.peek() {
            last_escape_tick.set(tick);
            show_download_menu.set(false);
            show_playlist_menu.set(false);
            show_share_menu.set(false);
            show_notif_menu.set(false);
        }
    });

    let mgr_dl = Arc::clone(&ctx.downloads);
    let alive_dl = Arc::clone(&alive);
    use_hook(move || {
        spawn(async move {
            let mut rx = mgr_dl.subscribe();
            loop {
                if !alive_dl.load(Ordering::SeqCst) {
                    break;
                }
                let next_snap = mgr_dl.snapshot();
                if *dl_snapshot.peek() != next_snap {
                    dl_snapshot.set(next_snap);
                }
                if rx.changed().await.is_err() {
                    break;
                }
            }
        });
    });

    let vid_mem = video_id.clone();
    let ctx_mem = ctx.clone();
    let alive_mem = Arc::clone(&alive);
    use_effect(move || {
        let has_web_now = *auth.has_web.read();
        let auth_ver = *auth.version.read();
        let menu_open = show_playlist_menu();
        if *remote_pl_auth_ver.peek() != auth_ver {
            remote_pl_auth_ver.set(auth_ver);
            remote_playlists.set(None);
            remote_pl_loading.set(false);
            membership_loaded_for.set(None);
            membership_playlists.write().clear();
            wl_remote_saved.set(None);
            remote_added_ids.write().clear();
        }
        if !has_web_now {
            membership_loaded_for.set(None);
            wl_remote_saved.set(None);
            membership_playlists.write().clear();
            remote_added_ids.write().clear();
            return;
        }
        if !menu_open {
            return;
        }
        let key = (vid_mem.clone(), auth_ver);
        if membership_loaded_for.peek().as_ref() == Some(&key) {
            return;
        }
        membership_loaded_for.set(Some(key.clone()));
        let yt = ctx_mem.yt.clone();
        let vid = vid_mem.clone();
        let alive_flag = Arc::clone(&alive_mem);
        spawn(async move {
            if let Ok(memberships) = yt.video_playlist_memberships(&vid).await {
                if !alive_flag.load(Ordering::SeqCst)
                    || membership_loaded_for.peek().as_ref() != Some(&key)
                {
                    return;
                }
                let mut wl_saved = false;
                let mut added = HashSet::new();
                let mut playlists = Vec::new();
                let mut seen_pls = HashSet::new();
                for (pid, title, selected) in memberships {
                    if selected {
                        if pid == "WL" {
                            wl_saved = true;
                        }
                        added.insert(pid.clone());
                    }
                    if !pid.is_empty() && pid != "WL" && pid != "LL" && seen_pls.insert(pid.clone()) {
                        playlists.push((pid, title));
                    }
                }
                wl_remote_saved.set(Some(wl_saved));
                remote_added_ids.set(added);
                membership_playlists.set(playlists);
            }
        });
    });

    // Sync route (video_id, playlist_id, start_secs) with persistent player state.
    let vid_sync = video_id.clone();
    let pl_sync = playlist_id.clone();
    let ctx_sync = ctx.clone();
    let alive_sync = Arc::clone(&alive);
    use_effect(move || {
        let req_start = prop_start();
        let retrigger = *nav.nav_retrigger_tick.read();
        player.loop_playback.set(false);
        if *player.keep_mini_once.peek() {
            player.keep_mini_once.set(false);
        } else if *player.force_mini.peek() {
            player.force_mini.set(false);
        }
        let active_snap = player.active.peek().as_ref().map(|a| {
            (
                a.video.id.clone(),
                a.playlist_id.clone(),
                a.video.is_short,
                a.offline_playback.is_some(),
            )
        });
        let active_matches_vid = active_snap
            .as_ref()
            .is_some_and(|(id, _, _, _)| id == &vid_sync);
        if !active_matches_vid {
            last_applied_start.set(req_start);
            last_retrigger_tick.set(retrigger);
            let offline_hit = if *player.is_offline_session.peek() {
                player
                    .offline_map
                    .peek()
                    .get(&vid_sync)
                    .filter(|(p, _, _)| Path::new(p).exists())
                    .cloned()
            } else {
                None
            };
            if let Some((path, is_hls_bundle, sub)) = offline_hit {
                let meta = ctx_sync
                    .downloads
                    .snapshot()
                    .into_iter()
                    .find(|j| j.video.id == vid_sync)
                    .map(|j| j.video)
                    .or_else(|| {
                        player
                            .queue
                            .peek()
                            .iter()
                            .find(|v| v.id == vid_sync)
                            .cloned()
                    })
                    .unwrap_or_else(|| VideoItem {
                        id: vid_sync.clone(),
                        thumbnail: default_thumb(&vid_sync),
                        ..Default::default()
                    });
                player.open_offline_at(meta, path, is_hls_bundle, sub, req_start);
            } else {
                player.open_video_at(
                    VideoItem {
                        id: vid_sync.clone(),
                        thumbnail: default_thumb(&vid_sync),
                        ..Default::default()
                    },
                    pl_sync.clone(),
                    req_start,
                );
            }
        } else if let Some((_, cur_pl, was_short, is_offline)) = active_snap {
            if was_short && !is_offline {
                player.ensure_active_in_watch_queue();
            }
            if pl_sync.is_some() && !is_offline && cur_pl != pl_sync {
                if let Some(a) = player.active.write().as_mut()
                    && a.video.id == vid_sync
                {
                    a.playlist_id = pl_sync.clone();
                }
                synced_watch_for.set(None);
                let yt = ctx_sync.yt.clone();
                let vid = vid_sync.clone();
                let target_pl = pl_sync.clone();
                let expected_epoch = *player.load_epoch.peek();
                let alive_flag = Arc::clone(&alive_sync);
                spawn(async move {
                    if let Ok(fresh) = yt.watch_next(&vid, target_pl.as_deref()).await {
                        if !alive_flag.load(Ordering::SeqCst)
                            || *player.load_epoch.peek() != expected_epoch
                        {
                            return;
                        }
                        if let Some(pl) = &fresh.playlist
                            && !pl.items.is_empty()
                        {
                            let already_from_pl = player
                                .queue_source_playlist_id
                                .peek()
                                .as_deref()
                                == Some(pl.id.as_str());
                            let user_modified = *player.queue_user_modified.peek();
                            if already_from_pl {
                                if !user_modified {
                                    player.append_unseen_playlist_items(pl.items.clone());
                                }
                            } else if !user_modified {
                                player.sync_playlist_queue(pl.items.clone(), &vid);
                                player.queue_source_playlist_id.set(Some(pl.id.clone()));
                            }
                        }
                        if let Some(a) = player.active.write().as_mut()
                            && a.video.id == vid
                            && a.playlist_id == target_pl
                        {
                            a.watch = Some(fresh);
                        }
                    }
                });
            }
            let start_changed = req_start != *last_applied_start.peek();
            let retriggered = retrigger != *last_retrigger_tick.peek();
            if start_changed || retriggered {
                last_applied_start.set(req_start);
                last_retrigger_tick.set(retrigger);
                if let Some(secs) = req_start.filter(|s| s.is_finite() && *s >= 0.0) {
                    player.request_seek(secs);
                }
            }
        }
    });

    // Sync watch metadata, initial subscription/like states, related list, and transcript track.
    let vid_meta = video_id.clone();
    let pl_meta = playlist_id.clone();
    let ctx_meta = ctx.clone();
    let alive_meta = Arc::clone(&alive);
    use_effect(move || {
        let auth_ver = *auth.version.read();
        let active_snap = player
            .active
            .read()
            .as_ref()
            .filter(|a| a.video.id == vid_meta)
            .cloned();
        let Some(active) = active_snap else {
            return;
        };

        if auth_ver != *last_auth_ver.peek() {
            last_auth_ver.set(auth_ver);
            synced_watch_for.set(None);
            if !*auth.signed_in.peek() {
                subscribed.set(false);
                notif_pref.set(None);
                base_rating.set(0);
                rating.set(0);
            }
            if active.offline_playback.is_none() {
                let yt = ctx_meta.yt.clone();
                let vid = vid_meta.clone();
                let pl = active.playlist_id.clone().or_else(|| pl_meta.clone());
                let expected_epoch = *player.load_epoch.peek();
                let alive_flag = Arc::clone(&alive_meta);
                spawn(async move {
                    if let Ok(fresh) = yt.watch_next(&vid, pl.as_deref()).await {
                        if !alive_flag.load(Ordering::SeqCst)
                            || *player.load_epoch.peek() != expected_epoch
                            || *auth.version.peek() != auth_ver
                        {
                            return;
                        }
                        if let Some(a) = player.active.write().as_mut()
                            && a.video.id == vid
                        {
                            a.watch = Some(fresh);
                        }
                    }
                });
            }
            return;
        }

        if let Some(stream) = &active.stream
            && active.watch.is_none()
            && !stream.channel_id.is_empty()
        {
            let is_sub = *auth.signed_in.peek() && auth.is_channel_subscribed(&stream.channel_id);
            subscribed.set(is_sub);
        }

        let sync_key = (vid_meta.clone(), auth_ver);
        if let Some(w) = &active.watch
            && synced_watch_for.peek().as_ref() != Some(&sync_key)
        {
            synced_watch_for.set(Some(sync_key));
            let is_signed = *auth.signed_in.peek();
            if !w.channel.id.is_empty() {
                if is_signed {
                    subscribed.set(w.is_subscribed);
                    auth.set_channel_subscribed(w.channel.clone(), w.is_subscribed);
                } else {
                    subscribed.set(false);
                }
            }
            notif_pref.set(if is_signed { w.notification_pref } else { None });
            if is_signed {
                base_rating.set(w.like_status);
                rating.set(w.like_status);
            } else {
                base_rating.set(0);
                rating.set(0);
            }
            show_dl_formats.set(false);
            inf_triggered.set(None);
            let mut deduped = Vec::new();
            push_unique_related(&mut deduped, w.related.iter().cloned());
            let hit_cap = deduped.len() >= MAX_RELATED_ITEMS;
            related_items.set(deduped);
            related_cont.set(if hit_cap {
                None
            } else {
                w.related_continuation.clone()
            });
            related_error.set(None);
            if let Some(pl) = &w.playlist
                && !pl.items.is_empty()
            {
                let already_from_pl = player
                    .queue_source_playlist_id
                    .peek()
                    .as_deref()
                    == Some(pl.id.as_str());
                let user_modified = *player.queue_user_modified.peek();
                if already_from_pl {
                    if !user_modified {
                        player.append_unseen_playlist_items(pl.items.clone());
                    }
                } else if !user_modified {
                    let q = player.queue.peek();
                    let same_source = !q.is_empty()
                        && q.iter().all(|qv| pl.items.iter().any(|pv| pv.id == qv.id));
                    let has_custom_queue = pl_meta.is_none() && q.len() > 1 && !same_source;
                    drop(q);
                    if !has_custom_queue {
                        player.sync_playlist_queue(pl.items.clone(), &vid_meta);
                        player.queue_source_playlist_id.set(Some(pl.id.clone()));
                    }
                }
            }
        }
    });

    let run_related_load_more = {
        let yt = ctx.yt.clone();
        let alive_flag = Arc::clone(&alive);
        move |tok: String| {
            if *related_loading_more.peek() {
                return;
            }
            related_loading_more.set(true);
            related_error.set(None);
            let yt = yt.clone();
            let alive_flag = Arc::clone(&alive_flag);
            spawn(async move {
                match yt.related_continue(&tok).await {
                    Ok(page) => {
                        if !alive_flag.load(Ordering::SeqCst) {
                            return;
                        }
                        let hit_cap = {
                            let mut list = related_items.write();
                            push_unique_related(&mut list, page.items);
                            list.len() >= MAX_RELATED_ITEMS
                        };
                        related_cont.set(if hit_cap { None } else { page.continuation });
                    }
                    Err(e) => {
                        if alive_flag.load(Ordering::SeqCst) {
                            related_error.set(Some(e.to_string()));
                        }
                    }
                }
                if alive_flag.load(Ordering::SeqCst) {
                    related_loading_more.set(false);
                }
            });
        }
    };

    {
        let inf_load_more = run_related_load_more.clone();
        let vid_inf = video_id.clone();
        use_effect(move || {
            let enabled = nav.settings.read().infinite_scroll;
            let cur_tab = side_tab();
            let active_snap = player
                .active
                .read()
                .as_ref()
                .filter(|a| a.video.id == vid_inf)
                .cloned();
            let has_chat = active_snap
                .as_ref()
                .and_then(|a| a.watch.as_ref())
                .is_some_and(|w| w.live_chat.is_some());
            let has_tr = active_snap
                .as_ref()
                .and_then(|a| a.stream.as_ref())
                .is_some_and(|s| !s.captions.is_empty());
            let on_related = match cur_tab {
                "chat" if has_chat => false,
                "transcript" if has_tr => false,
                _ => true,
            };
            let is_loading_more = related_loading_more();
            let has_err = related_error().is_some();
            let cont = related_cont();
            let item_count = related_items.read().len();
            let next_ep = *inf_epoch.peek() + 1;
            inf_epoch.set(next_ep);

            if !enabled
                || !on_related
                || is_loading_more
                || has_err
                || item_count >= MAX_RELATED_ITEMS
            {
                crate::ui::shell::stop_infinite_observer("yt-inf-watch-related");
                return;
            }
            let Some(token) = cont else {
                crate::ui::shell::stop_infinite_observer("yt-inf-watch-related");
                return;
            };
            if inf_triggered.peek().as_deref() == Some(token.as_str()) {
                crate::ui::shell::stop_infinite_observer("yt-inf-watch-related");
                return;
            }
            let mut eval = crate::ui::shell::observe_infinite_sentinel("yt-inf-watch-related");
            let mut trigger_load = inf_load_more.clone();
            spawn(async move {
                if let Ok(true) = eval.recv::<bool>().await {
                    if *inf_epoch.peek() != next_ep
                        || *related_loading_more.peek()
                        || related_error.peek().is_some()
                        || related_cont.peek().as_deref() != Some(token.as_str())
                        || inf_triggered.peek().as_deref() == Some(token.as_str())
                    {
                        return;
                    }
                    inf_triggered.set(Some(token.clone()));
                    trigger_load(token);
                }
            });
        });
    }

    let vid_chat = video_id.clone();
    let ctx_chat = ctx.clone();
    let alive_chat = Arc::clone(&alive);
    let chat_cancel_eff = Arc::clone(&chat_cancel);
    use_effect(move || {
        let cur_tab = side_tab();
        let all_mode = chat_mode_all();
        let retry_tick = chat_retry_tick();
        let auth_ver = *auth.version.read();
        let (live_chat, is_replay) = player
            .active
            .read()
            .as_ref()
            .filter(|a| a.video.id == vid_chat)
            .and_then(|a| a.watch.as_ref())
            .map(|w| (w.live_chat.clone(), w.live_chat_is_replay))
            .unwrap_or((None, false));

        if cur_tab != "chat" {
            if active_chat_key.peek().is_some() {
                active_chat_key.set(None);
                let next_ep = *chat_epoch.peek() + 1;
                chat_epoch.set(next_ep);
                chat_cancel_eff.notify_waiters();
            }
            return;
        }

        let Some((top_tok, all_tok)) = live_chat else {
            return;
        };

        let key = (vid_chat.clone(), all_mode, is_replay, retry_tick, auth_ver);
        if active_chat_key.peek().as_ref() == Some(&key) {
            return;
        }
        active_chat_key.set(Some(key));
        let epoch = *chat_epoch.peek() + 1;
        chat_epoch.set(epoch);
        chat_cancel_eff.notify_waiters();
        chat_messages.set(Vec::new());
        chat_seen_ids.set(HashSet::new());
        chat_error.set(None);
        chat_send_error.set(None);
        chat_ended.set(false);
        chat_send_params.set(None);
        let seq_reset = chat_scroll_eval_seq.peek().wrapping_add(1);
        chat_scroll_eval_seq.set(seq_reset);
        chat_at_bottom.set(true);
        let _ = document::eval(CHAT_SCROLL_RESET_JS);

        let initial_tok = if all_mode { all_tok } else { top_tok };
        let mut tok = initial_tok.clone();
        let yt = ctx_chat.yt.clone();
        let mut net_rx = ctx_chat.network_gen.subscribe();
        let _ = net_rx.borrow_and_update();
        let alive_flag = Arc::clone(&alive_chat);
        let cancel = Arc::clone(&chat_cancel_eff);
        spawn(async move {
            let mut err_retries = 0u32;
            let mut first_poll = true;
            let mut force_resync = false;
            let mut last_replay_sync: Option<(u64, Instant)> = None;
            loop {
                if !alive_flag.load(Ordering::SeqCst) || *chat_epoch.peek() != epoch {
                    break;
                }
                let cur_ms = ((*player.current_time.peek()).max(0.0) * 1000.0) as u64;
                let is_playing = *player.playing.peek();
                let rate = (*player.playback_rate.peek()).clamp(0.25, 4.0);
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
                        chat_messages.set(Vec::new());
                        chat_seen_ids.set(HashSet::new());
                        chat_ended.set(false);
                        let seq_bump = chat_scroll_eval_seq.peek().wrapping_add(1);
                        chat_scroll_eval_seq.set(seq_bump);
                        chat_at_bottom.set(true);
                        let _ = document::eval(CHAT_SCROLL_RESET_JS);
                    }
                    if seeked || cur_ms > 500 {
                        Some(cur_ms)
                    } else {
                        None
                    }
                } else {
                    None
                };
                first_poll = false;
                let batch_res = tokio::select! {
                    _ = cancel.notified() => break,
                    res = yt.live_chat_at(&tok, is_replay, offset_ms) => res,
                };
                match batch_res {
                    Ok(batch) => {
                        if !alive_flag.load(Ordering::SeqCst) || *chat_epoch.peek() != epoch {
                            break;
                        }
                        err_retries = 0;
                        if is_replay {
                            let after_ms =
                                ((*player.current_time.peek()).max(0.0) * 1000.0) as u64;
                            last_replay_sync = Some((after_ms, Instant::now()));
                        }
                        if chat_error.peek().is_some() {
                            chat_error.set(None);
                        }
                        if *chat_ended.peek() {
                            chat_ended.set(false);
                        }
                        if batch.send_params.is_some() {
                            chat_send_params.set(batch.send_params.clone());
                        }
                        let mut added = false;
                        if !batch.messages.is_empty() {
                            let mut seen = chat_seen_ids.write();
                            let mut msgs = chat_messages.write();
                            for m in batch.messages {
                                if m.id.is_empty() || seen.insert(m.id.clone()) {
                                    msgs.push(m);
                                    added = true;
                                }
                            }
                            if msgs.len() > 300 {
                                let drop_n = msgs.len() - 300;
                                msgs.drain(0..drop_n);
                            }
                            if seen.len() > 600 {
                                *seen = msgs
                                    .iter()
                                    .filter(|m| !m.id.is_empty())
                                    .map(|m| m.id.clone())
                                    .collect();
                            }
                        }
                        if added && *chat_at_bottom.peek() {
                            let _ = document::eval(CHAT_AUTO_SCROLL_JS);
                        }
                        let Some(next_tok) = batch.next else {
                            chat_ended.set(true);
                            if !is_replay {
                                break;
                            }
                            loop {
                                tokio::select! {
                                    _ = cancel.notified() => break,
                                    _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                                }
                                if !alive_flag.load(Ordering::SeqCst) || *chat_epoch.peek() != epoch {
                                    break;
                                }
                                let now_ms =
                                    ((*player.current_time.peek()).max(0.0) * 1000.0) as u64;
                                if last_replay_sync
                                    .is_some_and(|(prev_ms, _)| now_ms.abs_diff(prev_ms) > 8_000)
                                {
                                    chat_ended.set(false);
                                    force_resync = true;
                                    break;
                                }
                            }
                            if !alive_flag.load(Ordering::SeqCst) || *chat_epoch.peek() != epoch {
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
                                if !alive_flag.load(Ordering::SeqCst)
                                    || *chat_epoch.peek() != epoch
                                {
                                    break;
                                }
                                let step_cur_ms =
                                    ((*player.current_time.peek()).max(0.0) * 1000.0) as u64;
                                let step_playing = *player.playing.peek();
                                let step_rate = (*player.playback_rate.peek()).clamp(0.25, 4.0);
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
                        if !alive_flag.load(Ordering::SeqCst) || *chat_epoch.peek() != epoch {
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
                        chat_error.set(Some(e.to_string()));
                        let reconnected = tokio::select! {
                            _ = cancel.notified() => false,
                            res = net_rx.changed() => res.is_ok(),
                        };
                        if !reconnected
                            || !alive_flag.load(Ordering::SeqCst)
                            || *chat_epoch.peek() != epoch
                        {
                            break;
                        }
                        chat_error.set(None);
                        err_retries = 0;
                        tok = initial_tok.clone();
                        if is_replay {
                            force_resync = true;
                        }
                    }
                }
            }
        });
    });

    let settings = nav.settings.read().clone();
    let ui_lang = settings.ui_language.clone();
    let active_media = player
        .active
        .read()
        .as_ref()
        .filter(|a| a.video.id == video_id)
        .cloned();
    let theater = *player.theater.read();
    let force_mini = *player.force_mini.read();
    let is_offline = active_media
        .as_ref()
        .is_some_and(|a| a.offline_playback.is_some());

    let watch = active_media.as_ref().and_then(|a| a.watch.clone());
    let stream = active_media.as_ref().and_then(|a| a.stream.clone());
    let ryd = active_media.as_ref().and_then(|a| a.ryd.clone());
    let active_loading = active_media.as_ref().is_some_and(|a| a.loading);
    let active_error = active_media.as_ref().and_then(|a| a.error.clone());

    let title = watch
        .as_ref()
        .map(|w| w.title.clone())
        .filter(|t| !t.is_empty())
        .or_else(|| stream.as_ref().map(|s| s.title.clone()).filter(|t| !t.is_empty()))
        .or_else(|| {
            active_media
                .as_ref()
                .map(|a| a.video.title.clone())
                .filter(|t| !t.is_empty())
        })
        .unwrap_or_else(|| video_id.clone());

    let channel_id = watch
        .as_ref()
        .map(|w| w.channel.id.clone())
        .filter(|id| !id.is_empty())
        .or_else(|| stream.as_ref().map(|s| s.channel_id.clone()).filter(|id| !id.is_empty()))
        .or_else(|| {
            active_media
                .as_ref()
                .and_then(|a| a.video.channel_id.clone())
        })
        .unwrap_or_default();
    let channel_name = watch
        .as_ref()
        .map(|w| w.channel.name.clone())
        .filter(|n| !n.is_empty())
        .or_else(|| stream.as_ref().map(|s| s.author.clone()).filter(|n| !n.is_empty()))
        .or_else(|| {
            active_media
                .as_ref()
                .map(|a| a.video.channel_name.clone())
                .filter(|n| !n.is_empty())
        })
        .unwrap_or_default();
    let channel_avatar = watch
        .as_ref()
        .and_then(|w| w.channel.avatar.clone())
        .or_else(|| active_media.as_ref().and_then(|a| a.video.channel_avatar.clone()));
    let channel_subs = watch.as_ref().and_then(|w| w.channel.subscribers_text.clone());

    let likes_str = super::shorts::format_optimistic_likes(
        watch.as_ref().and_then(|w| w.likes_text.as_deref()),
        ryd.as_ref().map(|r| r.likes),
        base_rating(),
        rating(),
        tr(&ui_lang, "Like"),
    );
    let dislikes_str = if settings.ryd {
        ryd.as_ref().map(|r| compact_number(r.dislikes))
    } else {
        None
    };

    let is_live = watch.as_ref().is_some_and(|w| w.is_live)
        || stream.as_ref().is_some_and(|s| s.is_live);

    let current_video_item = VideoItem {
        id: video_id.clone(),
        title: title.clone(),
        channel_name: channel_name.clone(),
        channel_id: (!channel_id.is_empty()).then(|| channel_id.clone()),
        channel_avatar: channel_avatar.clone(),
        thumbnail: default_thumb(&video_id),
        duration_secs: stream.as_ref().map(|s| s.length_secs),
        duration_text: stream
            .as_ref()
            .filter(|s| s.length_secs > 0)
            .map(|s| format_duration(s.length_secs)),
        views_text: watch.as_ref().map(|w| w.views_text.clone()),
        published_text: watch.as_ref().map(|w| w.date_text.clone()),
        is_live,
        ..Default::default()
    };

    let desc_text = watch.as_ref().map(|w| w.description.as_str()).unwrap_or("");
    if desc_source.peek().0 != video_id || desc_source.peek().1 != desc_text {
        desc_source.set((video_id.clone(), desc_text.to_string()));
    }
    let parsed_desc_segments = use_memo(move || {
        let guard = desc_source.read();
        std::rc::Rc::new(super::parse_rich_segments(&guard.1))
    });

    let has_web = *auth.has_web.read();
    let signed_in = *auth.signed_in.read();
    let in_watch_later = has_web && wl_remote_saved() == Some(true);

    let avail_heights: HashSet<u32> = stream
        .as_ref()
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
        vec![(tr(&ui_lang, "Download Best").to_string(), false, 0)];
    let std_heights = [4320u32, 2160, 1440, 1080, 720, 480, 360, 240, 144];
    let mut added_heights = 0usize;
    for h in std_heights {
        if avail_heights.contains(&h) {
            dl_options.push((format!("{h}p"), false, h));
            added_heights += 1;
        }
    }
    if added_heights == 0 {
        for h in [1080u32, 720, 480, 360] {
            dl_options.push((format!("{h}p"), false, h));
        }
    }
    dl_options.push((tr(&ui_lang, "Audio Only").to_string(), true, 0));

    let current_dl_snap = dl_snapshot.read().clone();
    let video_dl_job: Option<DownloadJobSnapshot> = current_dl_snap
        .iter()
        .filter(|j| j.video.id == video_id)
        .find(|j| {
            matches!(
                j.status,
                DownloadStatus::Downloading | DownloadStatus::Finalizing | DownloadStatus::Queued
            )
        })
        .or_else(|| {
            current_dl_snap
                .iter()
                .filter(|j| j.video.id == video_id)
                .find(|j| j.status == DownloadStatus::Paused)
        })
        .or_else(|| {
            current_dl_snap
                .iter()
                .filter(|j| j.video.id == video_id)
                .find(|j| j.status == DownloadStatus::Completed && j.path.as_ref().is_some_and(|p| !p.is_empty()))
        })
        .cloned();
    let offline_entries: Vec<(VideoItem, OfflineEntryMeta)> = current_dl_snap
        .iter()
        .filter(|j| j.status == DownloadStatus::Completed)
        .filter_map(|j| {
            j.path.as_ref().filter(|p| !p.is_empty()).map(|p| {
                let sub = j.subtitle_path.as_ref().filter(|sp| !sp.is_empty()).map(|sp| {
                    (
                        sp.clone(),
                        j.subtitle_lang.clone().unwrap_or_else(|| "en".into()),
                    )
                });
                (j.video.clone(), (p.clone(), j.is_hls_bundle, sub))
            })
        })
        .collect();

    let has_live_chat = watch.as_ref().is_some_and(|w| w.live_chat.is_some());
    let captions = stream
        .as_ref()
        .map(|s| s.captions.clone())
        .unwrap_or_default();
    let has_transcript = !captions.is_empty();

    let effective_side_tab = match side_tab() {
        "chat" if has_live_chat => "chat",
        "transcript" if has_transcript => "transcript",
        _ => "related",
    };

    let any_popover = show_download_menu() || show_playlist_menu() || show_share_menu() || show_notif_menu();
    let offline_fallback = current_dl_snap
        .iter()
        .find(|j| {
            j.video.id == video_id
                && j.status == DownloadStatus::Completed
                && j.path.as_ref().is_some_and(|p| !p.is_empty() && Path::new(p).exists())
        })
        .and_then(|j| {
            j.path.as_ref().map(|p| {
                let sub = j.subtitle_path.as_ref().filter(|sp| !sp.is_empty()).map(|sp| {
                    (
                        sp.clone(),
                        j.subtitle_lang.clone().unwrap_or_else(|| "en".into()),
                    )
                });
                (j.video.clone(), p.clone(), j.is_hls_bundle, sub)
            })
        })
        .or_else(|| {
            player
                .offline_map
                .peek()
                .get(&video_id)
                .filter(|(p, _, _)| Path::new(p).exists())
                .cloned()
                .map(|(p, is_hls, sub)| (current_video_item.clone(), p, is_hls, sub))
        });

    let is_invalid_id = !is_offline && !yt_core::json::is_valid_video_id(&video_id);
    let is_terminal_err = is_invalid_id
        || active_error
            .as_deref()
            .is_some_and(|e| is_terminal_video_error(&video_id, e));
    let hide_unavailable_meta = is_invalid_id
        || (watch.is_none() && stream.is_none() && active_error.is_some() && !is_offline);
    let player_undocked = *player.force_mini.read();
    let meta_panel = rsx! {
        if player_undocked && let Some(err) = active_error.filter(|_| stream.is_none() && !is_offline) {
            div { class: "status-box status-err",
                p { {crate::i18n::tr_str(&ui_lang, &err)} }
                if !is_terminal_err || offline_fallback.is_some() {
                    div { class: "row-gap", style: "margin-top: 0.625rem;",
                        if !is_terminal_err {
                            button {
                                class: "btn",
                                r#type: "button",
                                onclick: {
                                    let yt = ctx.yt.clone();
                                    let vid = video_id.clone();
                                    move |_| {
                                        yt.invalidate_stream(&vid);
                                        player.reload_current();
                                    }
                                },
                                {tr(&ui_lang, "Retry")}
                            }
                        }
                        if let Some((ov, opath, ohls, osub)) = offline_fallback.clone() {
                            {
                                let entries = offline_entries.clone();
                                rsx! {
                                    button {
                                        class: "btn btn-primary",
                                        r#type: "button",
                                        onclick: move |_| {
                                            let idx = entries
                                                .iter()
                                                .position(|(v, _)| v.id == ov.id)
                                                .unwrap_or(0);
                                            player.set_offline_queue(entries.clone(), idx);
                                            player.open_offline(ov.clone(), opath.clone(), ohls, osub.clone());
                                        },
                                        IconPlay { size: 15 }
                                        span { {tr(&ui_lang, "Play Offline")} }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else if player_undocked && active_loading && watch.is_none() && stream.is_none() && !is_offline {
            div { class: "status-box", {tr(&ui_lang, "Loading...")} }
        }

        if !hide_unavailable_meta {
            h1 { class: "watch-title", "{title}" }

            div { class: "watch-actions-row",
                div { class: "channel-chip",
                    if let Some(av) = &channel_avatar {
                        img {
                            class: "avatar-sm",
                            src: "{av}",
                            decoding: "async",
                            style: "width: 2.5rem; height: 2.5rem; cursor: pointer; flex-shrink: 0;",
                            onclick: {
                                let cid = channel_id.clone();
                                move |_| {
                                    if !cid.is_empty() {
                                        nav.navigate(Route::Channel { channel_id: cid.clone() });
                                    }
                                }
                            }
                        }
                    }
                    div { style: "min-width: 0; flex: 1;",
                        div {
                            style: "font-weight: 600; cursor: pointer; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;",
                            onclick: {
                                let cid = channel_id.clone();
                                move |_| {
                                    if !cid.is_empty() {
                                        nav.navigate(Route::Channel { channel_id: cid.clone() });
                                    }
                                }
                            },
                            "{channel_name}"
                        }
                        if let Some(subs) = &channel_subs {
                            div {
                                class: "card-sub",
                                style: "overflow: hidden; text-overflow: ellipsis; white-space: nowrap;",
                                "{subs}"
                            }
                        }
                    }
                    if !channel_id.is_empty() {
                        button {
                            class: if subscribed() { "btn" } else { "btn btn-primary" },
                            style: "flex-shrink: 0;",
                            onclick: {
                            let yt = ctx.yt.clone();
                            let cid = channel_id.clone();
                            let cname = channel_name.clone();
                            let cav = channel_avatar.clone();
                            move |_| {
                                if !yt.is_signed_in() {
                                    auth.open_add_account();
                                    return;
                                }
                                let prev = *subscribed.peek();
                                let next = !prev;
                                subscribed.set(next);
                                action_status.set(None);
                                if !next {
                                    show_notif_menu.set(false);
                                }
                                let ch_item = yt_core::ChannelItem {
                                    id: cid.clone(),
                                    name: cname.clone(),
                                    avatar: cav.clone(),
                                    ..Default::default()
                                };
                                auth.set_channel_subscribed(ch_item.clone(), next);
                                nav.bump_subs();
                                let yt = yt.clone();
                                let cid = cid.clone();
                                spawn(async move {
                                    if let Err(e) = yt.set_subscribed(&cid, next).await {
                                        subscribed.set(prev);
                                        auth.set_channel_subscribed(ch_item, prev);
                                        nav.bump_subs();
                                        action_status.set(Some((true, e.to_string())));
                                    }
                                });
                            }
                        },
                        {if subscribed() { tr(&ui_lang, "Subscribed") } else { tr(&ui_lang, "Subscribe") }}
                    }
                    if subscribed()
                        && has_web
                        && let Some(w) = watch.as_ref().filter(|w| {
                            w.notification_pref_all_params.is_some()
                                || w.notification_pref_personalized_params.is_some()
                                || w.notification_pref_none_params.is_some()
                        })
                    {
                        {
                            let pref_label = match notif_pref() {
                                Some(ChannelNotificationPref::All) => tr(&ui_lang, "All"),
                                Some(ChannelNotificationPref::Personalized) => tr(&ui_lang, "Personalized"),
                                Some(ChannelNotificationPref::None) => tr(&ui_lang, "None"),
                                None => tr(&ui_lang, "Notifications"),
                            };
                            let all_p = w.notification_pref_all_params.clone();
                            let pers_p = w.notification_pref_personalized_params.clone();
                            let none_p = w.notification_pref_none_params.clone();
                            rsx! {
                                div { class: "popover-anchor", style: "flex-shrink: 0;",
                                    button {
                                        class: "btn",
                                        r#type: "button",
                                        disabled: notif_busy(),
                                        title: tr(&ui_lang, "Notifications"),
                                        onclick: move |_| {
                                            let next = !*show_notif_menu.peek();
                                            show_notif_menu.set(next);
                                            if next {
                                                show_download_menu.set(false);
                                                show_playlist_menu.set(false);
                                                show_share_menu.set(false);
                                            }
                                        },
                                        IconBell { size: 15 }
                                        span { "{pref_label}" }
                                        IconChevronDown { size: 14 }
                                    }
                                    if show_notif_menu() {
                                        div { class: "popover-menu", style: "z-index: 45; min-width: 11.5625rem;",
                                            for (kind, label_key, params_opt) in [
                                                (ChannelNotificationPref::All, "All", all_p),
                                                (ChannelNotificationPref::Personalized, "Personalized", pers_p),
                                                (ChannelNotificationPref::None, "None", none_p),
                                            ] {
                                                if let Some(params) = params_opt {
                                                    {
                                                        let yt = ctx.yt.clone();
                                                        let is_cur = notif_pref() == Some(kind);
                                                        rsx! {
                                                            button {
                                                                key: "notif-{label_key}",
                                                                class: "popover-item",
                                                                r#type: "button",
                                                                disabled: notif_busy(),
                                                                onclick: move |_| {
                                                                    let prev = *notif_pref.peek();
                                                                    notif_pref.set(Some(kind));
                                                                    notif_busy.set(true);
                                                                    show_notif_menu.set(false);
                                                                    action_status.set(None);
                                                                    let yt = yt.clone();
                                                                    let params = params.clone();
                                                                    spawn(async move {
                                                                        if let Err(e) = yt.set_channel_notification_pref(&params).await {
                                                                            notif_pref.set(prev);
                                                                            action_status.set(Some((true, e.to_string())));
                                                                        }
                                                                        notif_busy.set(false);
                                                                    });
                                                                },
                                                                span { {tr(&ui_lang, label_key)} }
                                                                if is_cur {
                                                                    IconCheck { size: 15 }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "action-pills",
                if any_popover {
                    div {
                        style: "position: fixed; inset: 0; z-index: 44;",
                        onclick: move |_| {
                            show_download_menu.set(false);
                            show_playlist_menu.set(false);
                            show_share_menu.set(false);
                            show_notif_menu.set(false);
                        },
                    }
                }

                button {
                    class: if rating() == 1 { "btn btn-active" } else { "btn" },
                    r#type: "button",
                    onclick: {
                        let yt = ctx.yt.clone();
                        let vid = video_id.clone();
                        move |_| {
                            if !yt.is_signed_in() {
                                auth.open_add_account();
                                return;
                            }
                            let prev = *rating.peek();
                            let next = if prev == 1 { 0 } else { 1 };
                            rating.set(next);
                            action_status.set(None);
                            let yt = yt.clone();
                            let vid = vid.clone();
                            spawn(async move {
                                if let Err(e) = yt.rate_video(&vid, next).await {
                                    rating.set(prev);
                                    action_status.set(Some((true, e.to_string())));
                                }
                            });
                        }
                    },
                    IconThumbUp { size: 16 }
                    span { "{likes_str}" }
                }
                button {
                    class: if rating() == -1 { "btn btn-active" } else { "btn" },
                    r#type: "button",
                    onclick: {
                        let yt = ctx.yt.clone();
                        let vid = video_id.clone();
                        move |_| {
                            if !yt.is_signed_in() {
                                auth.open_add_account();
                                return;
                            }
                            let prev = *rating.peek();
                            let next = if prev == -1 { 0 } else { -1 };
                            rating.set(next);
                            action_status.set(None);
                            let yt = yt.clone();
                            let vid = vid.clone();
                            spawn(async move {
                                if let Err(e) = yt.rate_video(&vid, next).await {
                                    rating.set(prev);
                                    action_status.set(Some((true, e.to_string())));
                                }
                            });
                        }
                    },
                    IconThumbDown { size: 16 }
                    if let Some(dis) = &dislikes_str {
                        span { "{dis}" }
                    }
                }

                button {
                    class: if in_watch_later { "btn btn-active" } else { "btn" },
                    r#type: "button",
                    onclick: {
                        let yt = ctx.yt.clone();
                        let vid = video_id.clone();
                        let lang = ui_lang.clone();
                        move |_| {
                            if !*auth.has_web.peek() {
                                if *auth.signed_in.peek() {
                                    auth.open_connect_method();
                                } else {
                                    auth.open_add_account();
                                }
                                return;
                            }
                            let currently_in = *wl_remote_saved.peek() == Some(true);
                            let yt = yt.clone();
                            let vid = vid.clone();
                            let lang = lang.clone();
                            spawn(async move {
                                if currently_in {
                                    match yt.playlist_remove_video_by_id("WL", &vid).await {
                                        Ok(()) => {
                                            wl_remote_saved.set(Some(false));
                                            remote_added_ids.write().remove("WL");
                                            nav.show_toast(tr(&lang, "Remove from Watch Later"), false);
                                        }
                                        Err(e) => nav.show_toast(e.to_string(), true),
                                    }
                                } else {
                                    match yt.playlist_add_videos("WL", &[vid.as_str()]).await {
                                        Ok(()) => {
                                            wl_remote_saved.set(Some(true));
                                            remote_added_ids.write().insert("WL".into());
                                            nav.show_toast(tr(&lang, "Saved to Watch Later"), false);
                                        }
                                        Err(e) => nav.show_toast(e.to_string(), true),
                                    }
                                }
                            });
                        }
                    },
                    if in_watch_later {
                        IconCheck { size: 16 }
                    } else {
                        IconClock { size: 16 }
                    }
                    {tr(&ui_lang, "Watch Later")}
                }

                div { class: "popover-anchor",
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: move |_| {
                            let next = !*show_share_menu.peek();
                            show_share_menu.set(next);
                            if next {
                                show_download_menu.set(false);
                                show_playlist_menu.set(false);
                                show_notif_menu.set(false);
                            }
                        },
                        IconShare { size: 16 }
                        {tr(&ui_lang, "Share")}
                    }

                    if show_share_menu() {
                        {
                            let cur_secs = (*player.current_time.peek()).max(0.0) as u64;
                            let cur_ts = format_duration(cur_secs);
                            let vid_plain = video_id.clone();
                            let vid_ts = video_id.clone();
                            let vid_browser = video_id.clone();
                            let vid_embed = video_id.clone();
                            let lang_plain = ui_lang.clone();
                            let lang_ts = ui_lang.clone();
                            let lang_embed = ui_lang.clone();
                            rsx! {
                                div { class: "popover-menu", style: "z-index: 45;",
                                    button {
                                        class: "popover-item",
                                        r#type: "button",
                                        onclick: move |_| {
                                            super::copy_to_clipboard(&format!("https://www.youtube.com/watch?v={vid_plain}"));
                                            show_share_menu.set(false);
                                            nav.show_toast(tr(&lang_plain, "Link copied"), false);
                                        },
                                        span { {tr(&ui_lang, "Copy link")} }
                                        IconCopy { size: 15 }
                                    }
                                    button {
                                        class: "popover-item",
                                        r#type: "button",
                                        onclick: move |_| {
                                            let secs = (*player.current_time.peek()).max(0.0) as u64;
                                            super::copy_to_clipboard(&format!("https://www.youtube.com/watch?v={vid_ts}&t={secs}"));
                                            show_share_menu.set(false);
                                            nav.show_toast(tr(&lang_ts, "Link copied"), false);
                                        },
                                        span { {format!("{} {cur_ts}", tr(&ui_lang, "Copy at"))} }
                                        IconClock { size: 15 }
                                    }
                                    button {
                                        class: "popover-item",
                                        r#type: "button",
                                        onclick: move |_| {
                                            super::copy_to_clipboard(&format!(
                                                r#"<iframe width="560" height="315" src="https://www.youtube.com/embed/{vid_embed}" frameborder="0" allowfullscreen></iframe>"#
                                            ));
                                            show_share_menu.set(false);
                                            nav.show_toast(tr(&lang_embed, "Embed copied"), false);
                                        },
                                        span { {tr(&ui_lang, "Copy embed")} }
                                        IconCopy { size: 15 }
                                    }
                                    button {
                                        class: "popover-item",
                                        r#type: "button",
                                        onclick: move |_| {
                                            let share_url = format!("https://www.youtube.com/watch?v={vid_browser}");
                                            crate::ui::shell::open_external_url(&share_url);
                                            show_share_menu.set(false);
                                        },
                                        span { {tr(&ui_lang, "Open in browser")} }
                                        IconExternalLink { size: 15 }
                                    }
                                }
                            }
                        }
                    }
                }

                if !is_offline && !is_live {
                    {
                        let (dl_btn_class, dl_btn_label, dl_is_done) = match &video_dl_job {
                            Some(j) if j.status == DownloadStatus::Downloading => {
                                let pct = (j.progress * 100.0).clamp(0.0, 100.0);
                                ("btn btn-active", format!("{} {pct:.0}%", tr(&ui_lang, "Downloading")), false)
                            }
                            Some(j) if j.status == DownloadStatus::Queued => {
                                ("btn btn-active", tr(&ui_lang, "Queued").to_string(), false)
                            }
                            Some(j) if j.status == DownloadStatus::Finalizing => {
                                ("btn btn-active", tr(&ui_lang, "Finalizing").to_string(), false)
                            }
                            Some(j) if j.status == DownloadStatus::Paused => {
                                ("btn", tr(&ui_lang, "Paused").to_string(), false)
                            }
                            Some(j) if j.status == DownloadStatus::Completed => {
                                ("btn btn-active", tr(&ui_lang, "Completed").to_string(), true)
                            }
                            _ => ("btn", tr(&ui_lang, "Download").to_string(), false),
                        };
                        let job_is_active = video_dl_job.as_ref().is_some_and(|j| {
                            matches!(
                                j.status,
                                DownloadStatus::Queued
                                    | DownloadStatus::Downloading
                                    | DownloadStatus::Paused
                                    | DownloadStatus::Finalizing
                            )
                        });
                        rsx! {
                            div { class: "popover-anchor",
                                button {
                                    class: "{dl_btn_class}",
                                    r#type: "button",
                                    onclick: move |_| {
                                        let next = !*show_download_menu.peek();
                                        show_download_menu.set(next);
                                        if next {
                                            show_playlist_menu.set(false);
                                            show_share_menu.set(false);
                                            show_notif_menu.set(false);
                                        }
                                    },
                                    if dl_is_done {
                                        IconCheck { size: 16 }
                                    } else {
                                        IconDownload { size: 16 }
                                    }
                                    "{dl_btn_label}"
                                }

                                if show_download_menu() {
                                    div { class: "popover-menu", style: "z-index: 45; min-width: 15rem;",
                                        if let Some(ref job) = video_dl_job {
                                            if job.status == DownloadStatus::Completed {
                                                {
                                                    let path_opt = job.path.clone().filter(|p| !p.is_empty());
                                                    let is_hls_bundle = job.is_hls_bundle;
                                                    let sub = job
                                                        .subtitle_path
                                                        .as_ref()
                                                        .filter(|sp| !sp.is_empty())
                                                        .map(|sp| {
                                                            (
                                                                sp.clone(),
                                                                job.subtitle_lang.clone().unwrap_or_else(|| "en".into()),
                                                            )
                                                        });
                                                    let video = job.video.clone();
                                                    let entries = offline_entries.clone();
                                                    let u_lang = ui_lang.clone();
                                                    rsx! {
                                                        div {
                                                            style: "padding: 0.375rem 0.625rem; font-size: 0.75rem; color: var(--text-muted); border-bottom: 1px solid var(--border); margin-bottom: 0.25rem; display: flex; justify-content: space-between; align-items: center;",
                                                            span { {tr(&ui_lang, "Completed")} }
                                                            span { "{job.quality_label}" }
                                                        }
                                                        if let Some(path) = path_opt {
                                                            button {
                                                                class: "popover-item",
                                                                r#type: "button",
                                                                onclick: move |_| {
                                                                    if !Path::new(&path).exists() {
                                                                        action_status.set(Some((
                                                                            true,
                                                                            format!("{}: {path}", tr(&u_lang, "Downloaded file is missing on disk")),
                                                                        )));
                                                                        show_download_menu.set(false);
                                                                        return;
                                                                    }
                                                                    let vid = video.id.clone();
                                                                    let idx = entries
                                                                        .iter()
                                                                        .position(|(v, _)| v.id == vid)
                                                                        .unwrap_or(0);
                                                                    player.set_offline_queue(entries.clone(), idx);
                                                                    player.open_offline(
                                                                        video.clone(),
                                                                        path.clone(),
                                                                        is_hls_bundle,
                                                                        sub.clone(),
                                                                    );
                                                                    show_download_menu.set(false);
                                                                },
                                                                span { {tr(&ui_lang, "Play Offline")} }
                                                                IconPlay { size: 15 }
                                                            }
                                                        }
                                                        button {
                                                            class: "popover-item",
                                                            r#type: "button",
                                                            onclick: move |_| {
                                                                let next = !*show_dl_formats.peek();
                                                                show_dl_formats.set(next);
                                                            },
                                                            span { {tr(&ui_lang, "Download another quality / audio")} }
                                                            IconDownload { size: 15 }
                                                        }
                                                        button {
                                                            class: "popover-item",
                                                            r#type: "button",
                                                            onclick: move |_| {
                                                                show_download_menu.set(false);
                                                                nav.navigate(Route::Downloads);
                                                            },
                                                            span { {tr(&ui_lang, "Open Downloads")} }
                                                            IconExternalLink { size: 15 }
                                                        }
                                                    }
                                                }
                                            } else if job_is_active {
                                                {
                                                    let pct = (job.progress * 100.0).clamp(0.0, 100.0);
                                                    let jid = job.id.clone();
                                                    let is_paused = job.status == DownloadStatus::Paused;
                                                    let can_pause_resume = matches!(
                                                        job.status,
                                                        DownloadStatus::Queued
                                                            | DownloadStatus::Downloading
                                                            | DownloadStatus::Paused
                                                    );
                                                    let status_txt = match job.status {
                                                        DownloadStatus::Queued => tr(&ui_lang, "Queued"),
                                                        DownloadStatus::Downloading => tr(&ui_lang, "Downloading"),
                                                        DownloadStatus::Paused => tr(&ui_lang, "Paused"),
                                                        DownloadStatus::Finalizing => tr(&ui_lang, "Finalizing"),
                                                        _ => tr(&ui_lang, "Download"),
                                                    };
                                                    rsx! {
                                                        div { style: "padding: 0.375rem 0.625rem;",
                                                            div {
                                                                class: "card-sub",
                                                                style: "justify-content: space-between; margin-bottom: 0.25rem;",
                                                                span { "{status_txt} · {job.quality_label}" }
                                                                span { "{pct:.0}%" }
                                                            }
                                                            div { class: "progress-bar-outer",
                                                                div {
                                                                    class: "progress-bar-inner",
                                                                    style: "width: {pct:.1}%;",
                                                                }
                                                            }
                                                        }
                                                        if can_pause_resume {
                                                            button {
                                                                class: "popover-item",
                                                                r#type: "button",
                                                                onclick: {
                                                                    let downloads = Arc::clone(&ctx.downloads);
                                                                    let jid = jid.clone();
                                                                    move |_| {
                                                                        if is_paused {
                                                                            downloads.resume(&jid);
                                                                        } else {
                                                                            downloads.pause(&jid);
                                                                        }
                                                                        let next_snap = downloads.snapshot();
                                                                        if *dl_snapshot.peek() != next_snap {
                                                                            dl_snapshot.set(next_snap);
                                                                        }
                                                                    }
                                                                },
                                                                if is_paused {
                                                                    span { {tr(&ui_lang, "Resume")} }
                                                                    IconPlay { size: 15 }
                                                                } else {
                                                                    span { {tr(&ui_lang, "Pause")} }
                                                                    IconPause { size: 15 }
                                                                }
                                                            }
                                                        }
                                                        button {
                                                            class: "popover-item",
                                                            r#type: "button",
                                                            onclick: {
                                                                let downloads = Arc::clone(&ctx.downloads);
                                                                let jid = jid.clone();
                                                                move |_| {
                                                                    downloads.cancel(&jid);
                                                                    let next_snap = downloads.snapshot();
                                                                    if *dl_snapshot.peek() != next_snap {
                                                                        dl_snapshot.set(next_snap);
                                                                    }
                                                                    show_download_menu.set(false);
                                                                }
                                                            },
                                                            span { {tr(&ui_lang, "Cancel")} }
                                                            IconClose { size: 15 }
                                                        }
                                                        button {
                                                            class: "popover-item",
                                                            r#type: "button",
                                                            onclick: move |_| {
                                                                show_download_menu.set(false);
                                                                nav.navigate(Route::Downloads);
                                                            },
                                                            span { {tr(&ui_lang, "Open Downloads")} }
                                                            IconDownload { size: 15 }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        if !job_is_active && (!dl_is_done || show_dl_formats()) {
                                            for (label, audio_only, max_height) in dl_options {
                                                button {
                                                    class: "popover-item",
                                                    key: "dl-{label}",
                                                    r#type: "button",
                                                    onclick: {
                                                        let downloads = Arc::clone(&ctx.downloads);
                                                        let video = current_video_item.clone();
                                                        let st = settings.clone();
                                                        let lang = ui_lang.clone();
                                                        move |_| {
                                                            let audio_lang = (!st.original_audio && !st.language.is_empty())
                                                                .then(|| st.language.clone());
                                                            let queued = downloads.enqueue(DownloadRequest {
                                                                video: video.clone(),
                                                                audio_only,
                                                                max_height,
                                                                audio_lang,
                                                                codec_pref: st.codec_pref.clone(),
                                                            });
                                                            let next_snap = downloads.snapshot();
                                                            if *dl_snapshot.peek() != next_snap {
                                                                dl_snapshot.set(next_snap);
                                                            }
                                                            show_dl_formats.set(false);
                                                            show_download_menu.set(false);
                                                            action_status.set(Some((
                                                                false,
                                                                if queued {
                                                                    tr(&lang, "Queued download").into()
                                                                } else {
                                                                    tr(&lang, "Already downloaded or queued").into()
                                                                },
                                                            )));
                                                        }
                                                    },
                                                    span { "{label}" }
                                                    IconDownload { size: 15 }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else if is_offline {
                    button {
                        class: "btn btn-primary",
                        r#type: "button",
                        onclick: {
                            let vid_item = current_video_item.clone();
                            let pl_id = playlist_id.clone();
                            move |_| {
                                let cur_t = *player.current_time.peek();
                                synced_watch_for.set(None);
                                player.open_video(vid_item.clone(), pl_id.clone());
                                if cur_t > 0.5 {
                                    player.initial_seek.set(Some(cur_t));
                                }
                            }
                        },
                        IconPlay { size: 16 }
                        {tr(&ui_lang, "Watch Online")}
                    }
                }

                div { class: "popover-anchor",
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: {
                            let yt = ctx.yt.clone();
                            move |_| {
                                let next = !*show_playlist_menu.peek();
                                show_playlist_menu.set(next);
                                if next {
                                    show_download_menu.set(false);
                                    show_share_menu.set(false);
                                    show_notif_menu.set(false);
                                    let cur_auth_ver = *auth.version.peek();
                                    if *auth.has_web.peek()
                                        && (remote_playlists.peek().is_none()
                                            || *remote_pl_auth_ver.peek() != cur_auth_ver)
                                        && !*remote_pl_loading.peek()
                                    {
                                        fetch_owned_playlists(
                                            yt.clone(),
                                            cur_auth_ver,
                                            remote_pl_auth_ver,
                                            remote_pl_loading,
                                            remote_playlists,
                                        );
                                    }
                                }
                            }
                        },
                        IconBookmark { size: 16 }
                        {tr(&ui_lang, "Save")}
                    }

                    if show_playlist_menu() {
                        div {
                            class: "popover-menu",
                            style: "min-width: 16.875rem; max-height: 22.5rem; overflow-y: auto; padding: 0.625rem; z-index: 45;",
                            if !has_web {
                                div {
                                    class: "card-sub",
                                    style: "margin-bottom: 0.5rem;",
                                    if signed_in {
                                        {tr(&ui_lang, "Connect Browser or Cookies to manage playlists")}
                                    } else {
                                        {tr(&ui_lang, "Sign in to sync your YouTube playlists")}
                                    }
                                }
                                button {
                                    class: "btn btn-primary",
                                    r#type: "button",
                                    style: "width: 100%; justify-content: center;",
                                    onclick: move |_| {
                                        show_playlist_menu.set(false);
                                        if *auth.signed_in.peek() {
                                            auth.open_connect_method();
                                        } else {
                                            auth.open_add_account();
                                        }
                                    },
                                    if signed_in {
                                        {tr(&ui_lang, "Connect another method")}
                                    } else {
                                        {tr(&ui_lang, "Sign in")}
                                    }
                                }
                            } else {
                                {
                                    let mut owned_playlists: Vec<(String, String)> = Vec::new();
                                    let mut seen_pl_ids: HashSet<String> = HashSet::new();
                                    for (pid, ptitle) in membership_playlists.read().iter() {
                                        let id = pid.trim();
                                        if !id.is_empty()
                                            && id != "WL"
                                            && id != "LL"
                                            && seen_pl_ids.insert(id.to_string())
                                        {
                                            owned_playlists.push((id.to_string(), ptitle.clone()));
                                        }
                                    }
                                    for pl in auth.cloud_owned_playlists.read().iter() {
                                        let id = pl.id.trim();
                                        if !id.is_empty()
                                            && id != "WL"
                                            && id != "LL"
                                            && seen_pl_ids.insert(id.to_string())
                                        {
                                            owned_playlists.push((id.to_string(), pl.title.clone()));
                                        }
                                    }
                                    let remote_res = remote_playlists.read().clone();
                                    if let Some(Ok(rpls)) = &remote_res {
                                        for pl in rpls {
                                            let id = pl.id.trim();
                                            if !id.is_empty()
                                                && id != "WL"
                                                && id != "LL"
                                                && seen_pl_ids.insert(id.to_string())
                                            {
                                                owned_playlists.push((id.to_string(), pl.title.clone()));
                                            }
                                        }
                                    }
                                    let is_loading = remote_pl_loading();
                                    rsx! {
                                        div { class: "card-sub", style: "margin-bottom: 0.375rem; font-weight: 600;", {tr(&ui_lang, "YouTube Playlists")} }
                                        for (rid, rtitle) in owned_playlists.iter() {
                                            {
                                                let rid = rid.clone();
                                                let rtitle = rtitle.clone();
                                                let added = remote_added_ids.read().contains(&rid);
                                                let yt = ctx.yt.clone();
                                                let vid = video_id.clone();
                                                let u_lang = ui_lang.clone();
                                                let rid_btn = rid.clone();
                                                rsx! {
                                                    button {
                                                        class: "popover-item",
                                                        key: "rpl-{rid}",
                                                        r#type: "button",
                                                        onclick: move |_| {
                                                            let rid = rid_btn.clone();
                                                            let vid = vid.clone();
                                                            let yt = yt.clone();
                                                            let lang = u_lang.clone();
                                                            let was_added = remote_added_ids.peek().contains(&rid);
                                                            spawn(async move {
                                                                if was_added {
                                                                    match yt.playlist_remove_video_by_id(&rid, &vid).await {
                                                                        Ok(()) => {
                                                                            remote_added_ids.write().remove(&rid);
                                                                            nav.show_toast(tr(&lang, "Removed from playlist"), false);
                                                                        }
                                                                        Err(e) => nav.show_toast(e.to_string(), true),
                                                                    }
                                                                } else {
                                                                    match yt.playlist_add_videos(&rid, &[vid.as_str()]).await {
                                                                        Ok(()) => {
                                                                            remote_added_ids.write().insert(rid);
                                                                            nav.show_toast(tr(&lang, "Saved to YouTube playlist"), false);
                                                                        }
                                                                        Err(e) => nav.show_toast(e.to_string(), true),
                                                                    }
                                                                }
                                                            });
                                                        },
                                                        span { "{rtitle}" }
                                                        if added {
                                                            IconCheck { size: 15 }
                                                        } else {
                                                            IconPlus { size: 15 }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        if is_loading {
                                            div {
                                                class: "card-sub",
                                                style: if owned_playlists.is_empty() { "" } else { "margin-top: 0.25rem;" },
                                                {tr(&ui_lang, "Loading...")}
                                            }
                                        } else if let Some(Err(e)) = &remote_res {
                                            div {
                                                class: "card-sub",
                                                style: "color: var(--err-text); margin-top: 0.25rem; margin-bottom: 0.375rem;",
                                                "{e}"
                                            }
                                            button {
                                                class: "btn",
                                                r#type: "button",
                                                style: "padding: 0.25rem 0.625rem; font-size: 0.75rem;",
                                                onclick: {
                                                    let yt_retry = ctx.yt.clone();
                                                    move |_| {
                                                        if !*remote_pl_loading.peek() {
                                                            fetch_owned_playlists(
                                                                yt_retry.clone(),
                                                                *auth.version.peek(),
                                                                remote_pl_auth_ver,
                                                                remote_pl_loading,
                                                                remote_playlists,
                                                            );
                                                        }
                                                    }
                                                },
                                                {tr(&ui_lang, "Retry")}
                                            }
                                        } else if owned_playlists.is_empty() {
                                            div { class: "card-sub", {tr(&ui_lang, "No YouTube playlists found.")} }
                                        }
                                        form {
                                            class: "row-gap",
                                            style: "margin-top: 0.5rem; flex-wrap: nowrap;",
                                            onsubmit: {
                                                let yt = ctx.yt.clone();
                                                let vid = video_id.clone();
                                                let ok_lbl = tr(&ui_lang, "Playlist created").to_string();
                                                let mut nav_c = nav;
                                                let auth_c = auth;
                                                move |e| {
                                                    e.prevent_default();
                                                    if *creating_pl.peek() || !*auth.has_web.peek() {
                                                        return;
                                                    }
                                                    let name = new_pl_name.peek().trim().to_string();
                                                    if name.is_empty() {
                                                        return;
                                                    }
                                                    new_pl_name.set(String::new());
                                                    creating_pl.set(true);
                                                    let yt = yt.clone();
                                                    let vid = vid.clone();
                                                    let ok_lbl = ok_lbl.clone();
                                                    spawn(async move {
                                                        match yt
                                                            .playlist_create(
                                                                &name,
                                                                yt_core::PlaylistPrivacy::Private,
                                                                &[vid.as_str()],
                                                            )
                                                            .await
                                                        {
                                                            Ok(yt_id) => {
                                                                remote_added_ids.write().insert(yt_id.clone());
                                                                {
                                                                    let mut mpls = membership_playlists.write();
                                                                    if !mpls.iter().any(|(id, _)| id == &yt_id) {
                                                                        mpls.push((yt_id, name.clone()));
                                                                    }
                                                                }
                                                                let _ = crate::playlist_sync::refresh_cloud_playlists(&yt, auth_c).await;
                                                                nav_c.bump_playlists();
                                                                nav_c.show_toast(ok_lbl, false);
                                                            }
                                                            Err(e) => {
                                                                nav_c.show_toast(e.to_string(), true);
                                                            }
                                                        }
                                                        creating_pl.set(false);
                                                    });
                                                }
                                            },
                                            input {
                                                class: "text-input",
                                                style: "min-width: 0; flex: 1; padding: 0.3125rem 0.5rem;",
                                                placeholder: tr(&ui_lang, "New playlist name"),
                                                value: "{new_pl_name()}",
                                                oninput: move |e| new_pl_name.set(e.value()),
                                            }
                                            button {
                                                class: "btn",
                                                r#type: "submit",
                                                disabled: creating_pl(),
                                                style: "padding: 0.3125rem 0.625rem;",
                                                {tr(&ui_lang, "Create")}
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        }

        if let Some((is_err, msg)) = action_status() {
            div {
                class: if is_err { "status-box status-err status-box-compact" } else { "status-box status-box-compact" },
                style: "margin: 0.5rem 0;",
                "{msg}"
            }
        }

        if let Some(w) = &watch {
            div { class: "desc-box",
                div { class: "row-gap", style: "justify-content: space-between;",
                    div { style: "font-weight: 600;",
                        "{w.views_text}"
                        if !w.views_text.is_empty() && !w.date_text.is_empty() { " · " }
                        "{w.date_text}"
                    }
                    if w.description.chars().count() > 180 || w.description.lines().count() > 3 {
                        button {
                            class: "btn",
                            style: "padding: 0.1875rem 0.625rem; font-size: 0.75rem;",
                            r#type: "button",
                            onclick: move |_| {
                                let next = !*show_desc.peek();
                                show_desc.set(next);
                            },
                            {if show_desc() { tr(&ui_lang, "Show less") } else { tr(&ui_lang, "Show more") }}
                        }
                    }
                }
                if !w.description.is_empty() {
                    div {
                        class: if show_desc() { "desc-text" } else { "desc-text desc-clamped" },
                        {super::render_rich_segments(&parsed_desc_segments(), player, nav, ctx.yt.clone())}
                    }
                }
            }

            if !w.chapters.is_empty() {
                ActiveChaptersPanel { chapters: w.chapters.clone() }
            }

            div { class: "panel-card",
                super::CommentsSection {
                    key: "cmts-{video_id}",
                    video_id: video_id.clone(),
                    comments_token: w.comments_token.clone(),
                    sort_tokens: w.comments_sort.clone(),
                    comment_count_text: w.comment_count_text.clone(),
                    create_comment_params: w.create_comment_params.clone(),
                }
            }
        }
    };

    let sidebar_panel = rsx! {
        aside { class: "related-list",
            if has_live_chat || has_transcript {
                div { class: "side-tabs",
                    button {
                        class: if effective_side_tab == "related" { "chip active" } else { "chip" },
                        onclick: move |_| side_tab.set("related"),
                        {tr(&ui_lang, "Related")}
                    }
                    if has_live_chat {
                        button {
                            class: if effective_side_tab == "chat" { "chip active" } else { "chip" },
                            onclick: move |_| side_tab.set("chat"),
                            {tr(&ui_lang, "Live Chat")}
                        }
                    }
                    if has_transcript {
                        button {
                            class: if effective_side_tab == "transcript" { "chip active" } else { "chip" },
                            onclick: move |_| side_tab.set("transcript"),
                            {tr(&ui_lang, "Transcript")}
                        }
                    }
                }
            }

            {
                let side_tab_body = rsx! {
                    if effective_side_tab == "chat" && has_live_chat {
                div { class: "chat-panel",
                    div { class: "chat-header",
                        span { style: "font-weight: 700;", {tr(&ui_lang, "Live Chat")} }
                        div { class: "row-gap",
                            button {
                                class: if !chat_mode_all() { "chip active" } else { "chip" },
                                style: "padding: 0.25rem 0.625rem; font-size: 0.75rem;",
                                onclick: move |_| chat_mode_all.set(false),
                                {tr(&ui_lang, "Top Chat")}
                            }
                            button {
                                class: if chat_mode_all() { "chip active" } else { "chip" },
                                style: "padding: 0.25rem 0.625rem; font-size: 0.75rem;",
                                onclick: move |_| chat_mode_all.set(true),
                                {tr(&ui_lang, "Live Chat")}
                            }
                        }
                    }
                    div {
                        class: "chat-messages",
                        onmounted: move |_| {
                            let _ = document::eval(CHAT_SCROLL_BIND_JS);
                        },
                        onscroll: move |_| {
                            let seq = chat_scroll_eval_seq.peek().wrapping_add(1);
                            chat_scroll_eval_seq.set(seq);
                            spawn(async move {
                                tokio::time::sleep(Duration::from_millis(120)).await;
                                if *chat_scroll_eval_seq.peek() != seq {
                                    return;
                                }
                                let mut eval = document::eval(
                                    "const el = document.querySelector('.chat-messages'); const atBottom = el ? (el.scrollHeight - el.scrollTop - el.clientHeight <= 60) : true; if (atBottom) { window.__ytChatUserScrolledUp = false; if (el) el.__ytLastScrollHeight = el.scrollHeight; } dioxus.send(atBottom);",
                                );
                                if let Ok(at_bottom) = eval.recv::<bool>().await
                                    && *chat_scroll_eval_seq.peek() == seq
                                {
                                    chat_at_bottom.set(at_bottom);
                                }
                            });
                        },
                        if let Some(err) = chat_error() {
                            div { class: "status-box status-err status-box-compact", style: "margin: 0;",
                                div { "{err}" }
                                button {
                                    class: "btn",
                                    style: "margin-top: 0.375rem; padding: 0.1875rem 0.625rem; font-size: 0.75rem;",
                                    r#type: "button",
                                    onclick: move |_| {
                                        chat_error.set(None);
                                        chat_ended.set(false);
                                        active_chat_key.set(None);
                                        let next_tick = *chat_retry_tick.peek() + 1;
                                        chat_retry_tick.set(next_tick);
                                    },
                                    {tr(&ui_lang, "Retry")}
                                }
                            }
                        }
                        if chat_messages.read().is_empty() && chat_error().is_none() && !chat_ended() {
                            div { class: "card-sub", {tr(&ui_lang, "Waiting for chat messages...")} }
                        }
                        for (midx, m) in chat_messages.read().iter().enumerate() {
                            {
                                let role_class = match m.role {
                                    ChatRole::Owner => "chat-author chat-owner",
                                    ChatRole::Moderator => "chat-author chat-mod",
                                    ChatRole::Member => "chat-author chat-member",
                                    ChatRole::Viewer => "chat-author",
                                };
                                let msg_class = if m.paid.is_some() {
                                    "chat-msg chat-paid"
                                } else {
                                    "chat-msg"
                                };
                                let key_id = if m.id.is_empty() {
                                    format!("cm-{midx}")
                                } else {
                                    m.id.clone()
                                };
                                rsx! {
                                    div { class: "{msg_class}", key: "{key_id}",
                                        if let Some(paid) = &m.paid {
                                            div { style: "font-weight: 700; font-size: 0.75rem; margin-bottom: 0.125rem;", "{paid}" }
                                        }
                                        if let Some(photo) = &m.author_photo {
                                            img {
                                                class: "avatar-xs",
                                                src: "{photo}",
                                                loading: "lazy",
                                                decoding: "async",
                                                style: "vertical-align: middle; margin-right: 0.375rem;",
                                            }
                                        }
                                        span { class: "{role_class}", "{m.author}" }
                                        if m.verified {
                                            span {
                                                style: "display: inline-flex; align-items: center; margin-right: 0.25rem; color: var(--text-muted);",
                                                IconVerified { size: 12 }
                                            }
                                        }
                                        if m.runs.is_empty() {
                                            span { "{m.text}" }
                                        } else {
                                            for (ridx, run) in m.runs.iter().enumerate() {
                                                if let Some(url) = &run.emoji_url {
                                                    {
                                                        let alt_txt = run.emoji_alt.as_deref().unwrap_or("");
                                                        rsx! {
                                                            img {
                                                                key: "cr-{ridx}",
                                                                class: "chat-custom-emoji",
                                                                src: "{url}",
                                                                alt: "{alt_txt}",
                                                                title: "{alt_txt}",
                                                                decoding: "async",
                                                            }
                                                        }
                                                    }
                                                } else if let Some(txt) = &run.text {
                                                    span { key: "cr-{ridx}", "{txt}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if chat_ended() && chat_error().is_none() {
                        div {
                            class: "status-box status-box-compact",
                            style: "margin: 0.25rem 0.5rem; display: flex; align-items: center; justify-content: space-between; gap: 0.5rem;",
                            span { {tr(&ui_lang, "Live chat ended")} }
                            button {
                                class: "btn",
                                style: "padding: 0.1875rem 0.625rem; font-size: 0.75rem;",
                                r#type: "button",
                                onclick: move |_| {
                                    chat_ended.set(false);
                                    chat_error.set(None);
                                    active_chat_key.set(None);
                                    let next_tick = *chat_retry_tick.peek() + 1;
                                    chat_retry_tick.set(next_tick);
                                },
                                {tr(&ui_lang, "Reconnect")}
                            }
                        }
                    }
                    if !chat_at_bottom() {
                        div { style: "display: flex; justify-content: center; padding: 0.25rem; border-top: 1px solid var(--border);",
                            button {
                                class: "btn",
                                style: "padding: 0.1875rem 0.75rem; font-size: 0.75rem;",
                                r#type: "button",
                                onclick: move |_| {
                                    let seq = chat_scroll_eval_seq.peek().wrapping_add(1);
                                    chat_scroll_eval_seq.set(seq);
                                    chat_at_bottom.set(true);
                                    let _ = document::eval(
                                        "(() => { window.__ytChatUserScrolledUp = false; const el = document.querySelector('.chat-messages'); if (el) { el.scrollTop = el.scrollHeight; el.__ytLastScrollTop = el.scrollTop; el.__ytLastScrollHeight = el.scrollHeight; } })();",
                                    );
                                },
                                {tr(&ui_lang, "Jump to latest")}
                            }
                        }
                    }
                    if !watch.as_ref().is_some_and(|w| w.live_chat_is_replay) {
                        if let Some(err) = chat_send_error() {
                            div {
                                class: "status-box status-err status-box-compact",
                                style: "margin: 0.25rem 0.5rem 0; display: flex; align-items: center; justify-content: space-between; gap: 0.5rem;",
                                span { "{err}" }
                                button {
                                    class: "icon-btn",
                                    style: "width: 1.5rem; height: 1.5rem; flex-shrink: 0;",
                                    r#type: "button",
                                    title: tr(&ui_lang, "Close"),
                                    onclick: move |_| chat_send_error.set(None),
                                    IconClose { size: 13 }
                                }
                            }
                        }
                        if *auth.signed_in.read() {
                            form {
                                class: "chat-form",
                                onsubmit: {
                                    let yt = ctx.yt.clone();
                                    let cid = channel_id.clone();
                                    let vid = video_id.clone();
                                    move |e| {
                                        e.prevent_default();
                                        let msg = chat_draft.peek().trim().to_string();
                                        if msg.is_empty() || *chat_sending.peek() {
                                            return;
                                        }
                                        chat_sending.set(true);
                                        chat_send_error.set(None);
                                        let yt = yt.clone();
                                        let cid = cid.clone();
                                        let vid = vid.clone();
                                        let srv_params = chat_send_params.peek().clone();
                                        spawn(async move {
                                            let ch_opt = (!cid.is_empty()).then_some(cid.as_str());
                                            match yt.send_live_chat(&vid, ch_opt, &msg, srv_params.as_deref()).await {
                                                Ok(()) => {
                                                    chat_draft.set(String::new());
                                                }
                                                Err(e) => {
                                                    chat_send_error.set(Some(e.to_string()));
                                                }
                                            }
                                            chat_sending.set(false);
                                        });
                                    }
                                },
                                input {
                                    class: "text-input",
                                    style: "min-width: 0; flex: 1;",
                                    placeholder: tr(&ui_lang, "Say something..."),
                                    value: "{chat_draft()}",
                                    oninput: move |e| {
                                        chat_draft.set(e.value());
                                        if chat_send_error.peek().is_some() {
                                            chat_send_error.set(None);
                                        }
                                    },
                                }
                                button {
                                    class: "btn btn-primary",
                                    r#type: "submit",
                                    disabled: chat_sending() || chat_draft().trim().is_empty(),
                                    {tr(&ui_lang, "Submit")}
                                }
                            }
                        } else {
                            div { class: "chat-form",
                                button {
                                    class: "btn",
                                    style: "width: 100%; justify-content: center;",
                                    onclick: move |_| auth.show_auth_modal.set(true),
                                    {tr(&ui_lang, "Sign in")}
                                }
                            }
                        }
                    }
                }
            } else if effective_side_tab == "transcript" && has_transcript {
                TranscriptSidebarPanel {
                    key: "transcript-{video_id}",
                    video_id: video_id.clone(),
                    captions,
                    action_status,
                }
            } else {
                div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 0.25rem;",
                    span { class: "card-sub", style: "font-weight: 600;", {tr(&ui_lang, "Up Next")} }
                    label {
                        class: "card-sub",
                        style: "display: inline-flex; align-items: center; gap: 0.375rem; cursor: pointer;",
                        input {
                            class: "toggle-switch",
                            r#type: "checkbox",
                            checked: settings.autoplay_next,
                            onchange: {
                                let ctx = ctx.clone();
                                move |e| {
                                    let checked = e.checked();
                                    let next = ctx.apply_settings(|st| st.autoplay_next = checked);
                                    nav.settings.set(next);
                                }
                            },
                        }
                        {tr(&ui_lang, "Autoplay next")}
                    }
                }

                {
                    let resolved_pl: Option<(String, String, Vec<VideoItem>)> = watch
                        .as_ref()
                        .and_then(|w| w.playlist.as_ref())
                        .filter(|pl| !pl.items.is_empty())
                        .map(|pl| (pl.title.clone(), pl.id.clone(), pl.items.clone()));
                    let shuffle_on = (player.shuffle)();
                    let repeat_mode = (player.repeat_mode)();
                    if let Some((pl_title, pl_id, pl_items)) = resolved_pl {
                        let cur_pos = pl_items
                            .iter()
                            .position(|v| v.id == video_id)
                            .map(|i| i + 1)
                            .unwrap_or(0);
                        let total_pl = pl_items.len();
                        let pl_items = std::rc::Rc::new(pl_items);
                        let pl_items_all = std::rc::Rc::clone(&pl_items);
                        rsx! {
                            div { class: "panel-card",
                                div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 0.5rem;",
                                    div { style: "min-width: 0; flex: 1;",
                                        div { style: "font-weight: 700; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;", "{pl_title}" }
                                        div { class: "card-sub", "{cur_pos} / {total_pl}" }
                                    }
                                    div { class: "row-gap", style: "gap: 0.25rem;",
                                        button {
                                            class: if shuffle_on { "icon-btn btn-active" } else { "icon-btn" },
                                            style: "width: 1.75rem; height: 1.75rem;",
                                            r#type: "button",
                                            title: tr(&ui_lang, "Shuffle"),
                                            onclick: move |_| player.toggle_shuffle(),
                                            IconShuffle { size: 15 }
                                        }
                                        button {
                                            class: if repeat_mode != 0 { "icon-btn btn-active" } else { "icon-btn" },
                                            style: "width: 1.75rem; height: 1.75rem;",
                                            r#type: "button",
                                            title: match repeat_mode {
                                                1 => tr(&ui_lang, "Repeat All"),
                                                2 => tr(&ui_lang, "Repeat One"),
                                                _ => tr(&ui_lang, "Repeat"),
                                            },
                                            onclick: move |_| {
                                                let next = (*player.repeat_mode.peek() + 1) % 3;
                                                player.repeat_mode.set(next);
                                            },
                                            if repeat_mode == 2 {
                                                IconRepeatOne { size: 15 }
                                            } else {
                                                IconRepeat { size: 15 }
                                            }
                                        }
                                        button {
                                            class: "btn",
                                            style: "padding: 0.25rem 0.625rem; font-size: 0.75rem;",
                                            r#type: "button",
                                            onclick: {
                                                let lang = ui_lang.clone();
                                                move |_| {
                                                    for v in pl_items_all.iter() {
                                                        player.enqueue_end(v.clone());
                                                    }
                                                    action_status.set(Some((false, format!("{} {}", pl_items_all.len(), tr(&lang, "videos added to queue")))));
                                                }
                                            },
                                            {tr(&ui_lang, "Add all")}
                                        }
                                    }
                                }
                                div { class: "watch-playlist-scroll",
                                    for (pidx, pv) in pl_items.iter().enumerate() {
                                        {
                                            let pid_nav = pl_id.clone();
                                            let vid_id = pv.id.clone();
                                            let is_cur = pv.id == video_id;
                                            let pl_items_click = std::rc::Rc::clone(&pl_items);
                                            rsx! {
                                                div {
                                                    class: "related-item",
                                                    style: if is_cur {
                                                        "margin-bottom: 0.5rem; background: rgba(62, 166, 255, 0.14); border-radius: 0.5rem; padding: 0.25rem;"
                                                    } else {
                                                        "margin-bottom: 0.5rem;"
                                                    },
                                                    key: "pl-{pv.id}-{pidx}",
                                                    onclick: move |_| {
                                                        player.set_queue_and_play((*pl_items_click).clone(), pidx, Some(pid_nav.clone()));
                                                        nav.navigate(Route::watch(vid_id.clone(), Some(pid_nav.clone())));
                                                    },
                                                    div { class: "thumb-wrap",
                                                        img { class: "thumb-img", src: "{pv.thumbnail}", loading: "lazy", decoding: "async" }
                                                        if let Some(dur) = &pv.duration_text {
                                                            span { class: "badge-duration", "{dur}" }
                                                        }
                                                    }
                                                    div {
                                                        div { class: "card-title", "{pv.title}" }
                                                        div { class: "card-sub", "{pv.channel_name}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }

                for item in related_items.read().iter().cloned() {
                    match item {
                        Item::Video(rv) if !is_filtered(&rv, &settings) => {
                            let vid_id = rv.id.clone();
                            let rv_click = rv.clone();
                            let ch_id = rv.channel_id.clone();
                            rsx! {
                                div {
                                    class: "related-item",
                                    key: "rel-{rv.id}",
                                    onclick: move |_| {
                                        player.open_video(rv_click.clone(), None);
                                        nav.navigate(Route::watch(vid_id.clone(), None));
                                    },
                                    div { class: "thumb-wrap",
                                        img { class: "thumb-img", src: "{rv.thumbnail}", loading: "lazy", decoding: "async" }
                                        if rv.is_live {
                                            span { class: "badge-duration badge-live", {tr(&ui_lang, "LIVE")} }
                                        } else if let Some(dur) = &rv.duration_text {
                                            span { class: "badge-duration", "{dur}" }
                                        }
                                    }
                                    div {
                                        div { class: "card-title", "{rv.title}" }
                                        if !rv.channel_name.is_empty() {
                                            div {
                                                class: if ch_id.is_some() { "card-sub link-muted" } else { "card-sub" },
                                                style: if ch_id.is_some() { "cursor: pointer;" } else { "" },
                                                onclick: move |e: MouseEvent| {
                                                    if let Some(cid) = &ch_id {
                                                        e.stop_propagation();
                                                        nav.navigate(Route::Channel { channel_id: cid.clone() });
                                                    }
                                                },
                                                "{rv.channel_name}"
                                            }
                                        }
                                        if let Some(views) = &rv.views_text {
                                            div { class: "card-sub", "{views}" }
                                        }
                                    }
                                }
                            }
                        }
                        Item::Playlist(rp) => {
                            let pid = rp.id.clone();
                            let first_vid = rp.first_video_id.clone();
                            let thumb_opt = rp.thumbnail.clone().filter(|t| !t.trim().is_empty());
                            let ch_opt = rp.channel_name.clone().filter(|s| !s.trim().is_empty());
                            rsx! {
                                div {
                                    class: "related-item",
                                    key: "rel-pl-{rp.id}",
                                    onclick: move |_| {
                                        if pid.starts_with("RD")
                                            && let Some(vid) = &first_vid
                                        {
                                            nav.navigate(Route::watch(vid.clone(), Some(pid.clone())));
                                        } else {
                                            nav.navigate(Route::Playlist {
                                                playlist_id: pid.clone(),
                                            });
                                        }
                                    },
                                    div { class: "thumb-wrap",
                                        if let Some(thumb) = thumb_opt {
                                            img { class: "thumb-img", src: "{thumb}", loading: "lazy", decoding: "async" }
                                        } else {
                                            div {
                                                class: "thumb-img",
                                                style: "display: flex; align-items: center; justify-content: center; color: var(--text-muted); font-size: 0.75rem;",
                                                {tr(&ui_lang, "Playlist")}
                                            }
                                        }
                                        if let Some(cnt) = &rp.video_count_text {
                                            span { class: "badge-duration", "{cnt}" }
                                        }
                                    }
                                    div {
                                        div { class: "card-title", "{rp.title}" }
                                        div { class: "card-sub",
                                            if let Some(ch) = ch_opt {
                                                {format!("{ch} · {}", tr(&ui_lang, "Playlist"))}
                                            } else {
                                                {tr(&ui_lang, "Playlist")}
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        _ => rsx! {},
                    }
                }

                if let Some(err) = related_error() {
                    div { class: "status-box status-err status-box-compact", "{err}" }
                }

                if let Some(rtok) = related_cont() {
                    div { class: "center-actions",
                        button {
                            class: "btn",
                            disabled: related_loading_more(),
                            onclick: {
                                let mut trigger_more = run_related_load_more.clone();
                                move |_| {
                                    trigger_more(rtok.clone());
                                }
                            },
                            {if related_loading_more() { tr(&ui_lang, "Loading...") } else { tr(&ui_lang, "Load more") }}
                        }
                    }
                    if settings.infinite_scroll
                        && related_items.read().len() < MAX_RELATED_ITEMS
                        && !related_loading_more()
                        && related_error().is_none()
                    {
                        div { id: "yt-inf-watch-related", class: "infinite-sentinel" }
                    }
                }
                    }
                };
                rsx! {
                    for (tk, body) in std::iter::once((effective_side_tab, side_tab_body)) {
                        div {
                            key: "{tk}",
                            class: "tab-panel-enter",
                            {body}
                        }
                    }
                }
            }
        }
    };

    let mini_banner = rsx! {
        if force_mini {
            div {
                class: "status-box row-gap",
                style: "justify-content: space-between; margin: 0; width: 100%; height: 100%; align-items: center; padding: 1.25rem;",
                span { style: "font-weight: 600;", {tr(&ui_lang, "Playing in Mini-player")} }
                button {
                    class: "btn btn-primary",
                    r#type: "button",
                    onclick: move |_| player.force_mini.set(false),
                    {tr(&ui_lang, "Restore")}
                }
            }
        }
    };

    let poster_url = active_media
        .as_ref()
        .map(|a| a.video.thumbnail.clone())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| default_thumb(&video_id));
    let show_ambient = settings.ambient_mode
        && !poster_url.is_empty()
        && !poster_url.contains('\'')
        && !poster_url.contains('"');

    let layout_class = if theater {
        "watch-layout theater-mode"
    } else {
        "watch-layout"
    };
    let slot_class = if theater {
        "player-slot slot-theater"
    } else {
        "player-slot"
    };
    rsx! {
        div {
            class: "{layout_class}",
            tabindex: "-1",
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    show_download_menu.set(false);
                    show_playlist_menu.set(false);
                    show_share_menu.set(false);
                    show_notif_menu.set(false);
                }
            },
            div { class: "watch-player-wrap",
                if show_ambient {
                    div {
                        class: "ambient-glow",
                        style: "background-image: url('{poster_url}');",
                    }
                }
                div { id: "yt-watch-player-slot", class: "{slot_class}",
                    {mini_banner}
                }
            }
            div { class: "watch-meta-col",
                {meta_panel}
            }
            {sidebar_panel}
        }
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
}
