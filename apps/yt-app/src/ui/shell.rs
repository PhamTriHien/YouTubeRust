use crate::state::{AppContext, AuthState, NavState, PlayerState, Route};
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::time::Duration;
use yt_core::{
    NotificationItem, NotificationTarget, ResolvedUrl, SearchFilter, VideoItem,
    innertube::parse_youtube_url,
};

pub(crate) fn open_external_url(url: &str) {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return;
    }
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    {
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", trimmed])
            .spawn();
    }
    #[cfg(all(feature = "desktop", target_os = "macos"))]
    {
        let _ = std::process::Command::new("open").arg(trimmed).spawn();
    }
    #[cfg(all(feature = "desktop", unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(trimmed).spawn();
    }
    #[cfg(target_os = "android")]
    {
        crate::android::open_external_url(trimmed);
    }
    #[cfg(not(any(feature = "desktop", target_os = "android")))]
    {
        let url_json = serde_json::to_string(trimmed).unwrap_or_else(|_| "\"\"".into());
        let _ = document::eval(&format!("window.open({url_json}, '_blank', 'noopener');"));
    }
}

pub(crate) fn scroll_main_to_top() {
    let _ = document::eval(
        "const el = document.getElementById('yt-main-scroll'); if (el) el.scrollTo({ top: 0, behavior: 'smooth' });",
    );
}

pub(crate) fn stop_infinite_observer(sentinel_id: &str) {
    let id_json = serde_json::to_string(sentinel_id).unwrap_or_else(|_| "\"\"".into());
    let _ = document::eval(&format!(
        "(() => {{ const k = '__ytInf_' + {id_json}; if (window[k]) {{ try {{ window[k](); }} catch (_) {{}} window[k] = null; }} }})();"
    ));
}

pub(crate) fn observe_infinite_sentinel(sentinel_id: &str) -> document::Eval {
    let id_json = serde_json::to_string(sentinel_id).unwrap_or_else(|_| "\"\"".into());
    document::eval(&format!(
        r#"(() => {{
            const id = {id_json};
            const key = '__ytInf_' + id;
            if (window[key]) {{
                try {{ window[key](); }} catch (_) {{}}
                window[key] = null;
            }}
            let done = false;
            let io = null;
            let rafId = 0;
            let timerId = 0;
            let retries = 0;
            let rootEl = null;
            const cleanup = () => {{
                done = true;
                if (rafId) {{ cancelAnimationFrame(rafId); rafId = 0; }}
                if (timerId) {{ clearTimeout(timerId); timerId = 0; }}
                if (io) {{ try {{ io.disconnect(); }} catch (_) {{}} io = null; }}
                if (rootEl) {{ rootEl.removeEventListener('scroll', check); }}
                window.removeEventListener('resize', check);
                if (window[key] === cleanup) window[key] = null;
            }};
            const fire = () => {{
                if (done) return;
                cleanup();
                dioxus.send(true);
            }};
            const check = () => {{
                if (done) return;
                const sentinel = document.getElementById(id);
                const root = document.getElementById('yt-main-scroll');
                if (!sentinel || !root) {{
                    cleanup();
                    dioxus.send(false);
                    return;
                }}
                const sr = sentinel.getBoundingClientRect();
                const rr = root.getBoundingClientRect();
                if (sr.top <= rr.bottom + 360) {{
                    fire();
                }}
            }};
            const attach = () => {{
                if (done) return;
                const sentinel = document.getElementById(id);
                const root = document.getElementById('yt-main-scroll');
                if (!sentinel || !root) {{
                    if (retries < 3) {{
                        retries += 1;
                        timerId = setTimeout(attach, 40);
                    }} else {{
                        cleanup();
                        dioxus.send(false);
                    }}
                    return;
                }}
                rootEl = root;
                if (typeof IntersectionObserver !== 'undefined') {{
                    io = new IntersectionObserver((entries) => {{
                        for (const entry of entries) {{
                            if (entry.isIntersecting) {{
                                fire();
                                break;
                            }}
                        }}
                    }}, {{ root, rootMargin: '360px 0px' }});
                    io.observe(sentinel);
                }}
                root.addEventListener('scroll', check, {{ passive: true }});
                window.addEventListener('resize', check, {{ passive: true }});
                rafId = requestAnimationFrame(check);
            }};
            window[key] = cleanup;
            attach();
        }})();"#
    ))
}

fn is_schemeless_yt_domain(trimmed: &str) -> bool {
    let host = trimmed
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        host.as_str(),
        "youtube.com"
            | "www.youtube.com"
            | "m.youtube.com"
            | "music.youtube.com"
            | "studio.youtube.com"
            | "youtu.be"
    )
}

fn normalize_youtube_input(trimmed: &str) -> Option<String> {
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Some(trimmed.to_string());
    }
    if is_schemeless_yt_domain(trimmed) {
        return Some(format!("https://{trimmed}"));
    }
    if trimmed.starts_with('@') && trimmed.len() > 1 && !trimmed.contains(char::is_whitespace) {
        return Some(format!("https://www.youtube.com/{trimmed}"));
    }
    None
}

fn should_suppress_suggestions(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || is_schemeless_yt_domain(trimmed)
        || (trimmed.starts_with('@') && !trimmed.contains(char::is_whitespace))
}

fn navigate_resolved(nav: &mut NavState, resolved: ResolvedUrl) {
    match resolved {
        ResolvedUrl::Video(video_id) => nav.navigate(Route::watch(video_id, None)),
        ResolvedUrl::Short(id) => nav.navigate(Route::Shorts {
            video_id: Some(id),
        }),
        ResolvedUrl::VideoAt {
            video_id,
            playlist_id,
            start_secs,
        } => nav.navigate(Route::Watch {
            video_id,
            playlist_id,
            start_secs: start_secs.map(|s| s as f64),
        }),
        ResolvedUrl::Channel(channel_id) => nav.navigate(Route::Channel { channel_id }),
        ResolvedUrl::Playlist(playlist_id) => nav.navigate(Route::Playlist {
            playlist_id,
            is_local: false,
        }),
    }
}

#[derive(Clone, PartialEq, Eq)]
struct SuggestEntry {
    text: String,
    is_history: bool,
}

#[component]
pub fn TopBar() -> Element {
    let ctx = use_context::<AppContext>();
    let mut nav = use_context::<NavState>();
    let mut auth = use_context::<AuthState>();
    let mut player = use_context::<PlayerState>();

    let mut query = use_signal(String::new);
    let mut suggests = use_signal(Vec::<SuggestEntry>::new);
    let mut show_suggest = use_signal(|| false);
    let mut highlighted_idx = use_signal(|| None::<usize>);
    let mut seq = use_signal(|| 0u64);
    let mut resolve_seq = use_signal(|| 0u64);

    let mut show_notifs = use_signal(|| false);
    let mut notifs = use_signal(Vec::<NotificationItem>::new);
    let mut notifs_cont = use_signal(|| None::<String>);
    let mut notifs_loading = use_signal(|| false);
    let mut notifs_loading_more = use_signal(|| false);
    let mut notifs_error = use_signal(|| None::<String>);
    let mut notif_req_seq = use_signal(|| 0u64);

    let mut show_account_menu = use_signal(|| false);
    let mut account_busy = use_signal(|| false);
    let mut account_error = use_signal(|| None::<String>);
    let mut prev_escape = use_signal(|| *nav.escape_tick.peek());

    use_effect(move || {
        let esc = *nav.escape_tick.read();
        if esc != *prev_escape.peek() {
            prev_escape.set(esc);
            let next_seq = *seq.peek() + 1;
            seq.set(next_seq);
            let next_nseq = *notif_req_seq.peek() + 1;
            notif_req_seq.set(next_nseq);
            highlighted_idx.set(None);
            show_suggest.set(false);
            show_notifs.set(false);
            show_account_menu.set(false);
        }
    });

    use_effect(move || {
        let route = nav.current();
        if let Route::Search { query: q, .. } = &route
            && *query.peek() != *q
        {
            query.set(q.clone());
        }
        let next_seq = *seq.peek() + 1;
        seq.set(next_seq);
        let next_rseq = *resolve_seq.peek() + 1;
        resolve_seq.set(next_rseq);
        let next_nseq = *notif_req_seq.peek() + 1;
        notif_req_seq.set(next_nseq);
        highlighted_idx.set(None);
        show_suggest.set(false);
        show_notifs.set(false);
        show_account_menu.set(false);
    });

    let submit_search = {
        let ctx = ctx.clone();
        move |raw: String| {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            let next_seq = *seq.peek() + 1;
            seq.set(next_seq);
            let rseq = *resolve_seq.peek() + 1;
            resolve_seq.set(rseq);
            highlighted_idx.set(None);
            show_suggest.set(false);
            show_notifs.set(false);
            show_account_menu.set(false);

            if let Some(normalized) = normalize_youtube_input(&trimmed) {
                if let Some(resolved) = parse_youtube_url(&normalized) {
                    navigate_resolved(&mut nav, resolved);
                    return;
                }
                let yt = ctx.yt.clone();
                let store = ctx.store.clone();
                let mut nav_async = nav;
                let fallback_q = trimmed;
                spawn(async move {
                    match yt.resolve_url(&normalized).await {
                        Ok(resolved) => {
                            if *resolve_seq.peek() == rseq {
                                navigate_resolved(&mut nav_async, resolved);
                            }
                        }
                        Err(_) => {
                            if *resolve_seq.peek() == rseq {
                                store.search_history_add(&fallback_q);
                                nav_async.navigate(Route::Search {
                                    query: fallback_q,
                                    filter: SearchFilter::default(),
                                });
                            }
                        }
                    }
                });
                return;
            }

            ctx.store.search_history_add(&trimmed);
            nav.navigate(Route::Search {
                query: trimmed,
                filter: SearchFilter::default(),
            });
        }
    };

    let mut submit_form = submit_search.clone();
    let mut submit_key = submit_search.clone();

    let suggest_items = suggests.read().clone();
    let active_suggest_idx = highlighted_idx();
    let queue_len = player.queue.read().len();
    let active_uploads = (auth.active_uploads)();
    let unseen_count = (auth.unseen_notifs)();
    let signed_in = (auth.signed_in)();
    let has_web = (auth.has_web)();
    let has_tv = (auth.has_tv)();
    let account = (auth.account)();
    let channels = (auth.channels)();
    let sync_status = (auth.sync_status)();
    let notif_items = notifs.read().clone();
    let ui_lang = nav.settings.read().ui_language.clone();

    let account_name = account
        .as_ref()
        .map(|a| a.name.trim())
        .filter(|n| !n.is_empty())
        .unwrap_or("YouTube account")
        .to_string();
    let account_initial = account_name
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "U".to_string());

    rsx! {
        header { class: "top-bar",
            div { class: "nav-arrows",
                button {
                    class: "icon-btn hamburger-btn",
                    r#type: "button",
                    title: crate::i18n::tr(&ui_lang, "Toggle sidebar"),
                    aria_label: crate::i18n::tr(&ui_lang, "Toggle sidebar"),
                    onclick: move |_| nav.toggle_sidebar(),
                    IconMenu {}
                }
                button {
                    class: "icon-btn nav-back-btn",
                    r#type: "button",
                    title: crate::i18n::tr(&ui_lang, "Back"),
                    aria_label: crate::i18n::tr(&ui_lang, "Back"),
                    disabled: !nav.can_back(),
                    onclick: move |_| {
                        if *player.is_fullscreen.peek() {
                            player.is_fullscreen.set(false);
                            crate::state::set_native_fullscreen(false);
                        }
                        nav.back();
                    },
                    IconBack {}
                }
                button {
                    class: "icon-btn desktop-nav-btn",
                    r#type: "button",
                    title: crate::i18n::tr(&ui_lang, "Forward"),
                    aria_label: crate::i18n::tr(&ui_lang, "Forward"),
                    disabled: !nav.can_forward(),
                    onclick: move |_| nav.forward(),
                    IconForward {}
                }
            }
            button {
                class: "brand-btn",
                r#type: "button",
                onclick: move |_| {
                    let next_seq = *seq.peek() + 1;
                    seq.set(next_seq);
                    highlighted_idx.set(None);
                    show_suggest.set(false);
                    show_notifs.set(false);
                    show_account_menu.set(false);
                    if matches!(nav.current(), Route::Home) {
                        scroll_main_to_top();
                        nav.bump_home_refresh();
                    } else {
                        nav.navigate(Route::Home);
                    }
                },
                span { class: "brand-mark", IconPlay { size: 12 } }
                span { class: "brand-label", "YouTube" }
            }
            div { class: "search-wrap",
                if show_suggest() && !suggest_items.is_empty() {
                    div {
                        style: "position: fixed; inset: 0; z-index: 59;",
                        onclick: move |_| {
                            let next_seq = *seq.peek() + 1;
                            seq.set(next_seq);
                            highlighted_idx.set(None);
                            show_suggest.set(false);
                        },
                    }
                }
                form {
                    class: "search-form",
                    style: "position: relative; z-index: 60;",
                    onsubmit: move |e| {
                        e.prevent_default();
                        submit_form(query());
                    },
                    input {
                        id: "yt-global-search",
                        class: "search-input",
                        r#type: "text",
                        placeholder: crate::i18n::tr(&ui_lang, "Search videos or paste YouTube URL"),
                        value: "{query()}",
                        onblur: move |_| {
                            let next_seq = *seq.peek() + 1;
                            seq.set(next_seq);
                            highlighted_idx.set(None);
                            show_suggest.set(false);
                        },
                        onkeydown: move |e| {
                            let len = suggests.peek().len();
                            match e.key() {
                                Key::Escape => {
                                    let next_seq = *seq.peek() + 1;
                                    seq.set(next_seq);
                                    highlighted_idx.set(None);
                                    show_suggest.set(false);
                                }
                                Key::ArrowDown if len > 0 => {
                                    e.prevent_default();
                                    if !*show_suggest.peek() {
                                        show_suggest.set(true);
                                    }
                                    let next = match *highlighted_idx.peek() {
                                        None => 0,
                                        Some(i) => (i + 1) % len,
                                    };
                                    highlighted_idx.set(Some(next));
                                }
                                Key::ArrowUp if len > 0 => {
                                    e.prevent_default();
                                    if !*show_suggest.peek() {
                                        show_suggest.set(true);
                                    }
                                    let next = match *highlighted_idx.peek() {
                                        None | Some(0) => len - 1,
                                        Some(i) => i - 1,
                                    };
                                    highlighted_idx.set(Some(next));
                                }
                                Key::Enter => {
                                    if *show_suggest.peek()
                                        && let Some(idx) = *highlighted_idx.peek()
                                        && let Some(entry) = suggests.peek().get(idx).cloned()
                                    {
                                        e.prevent_default();
                                        query.set(entry.text.clone());
                                        submit_key(entry.text);
                                    }
                                }
                                _ => {}
                            }
                        },
                        onfocus: {
                            let store = ctx.store.clone();
                            move |_| {
                                show_notifs.set(false);
                                show_account_menu.set(false);
                                if query().trim().is_empty() {
                                    let recent: Vec<SuggestEntry> = store
                                        .search_history("", 6)
                                        .into_iter()
                                        .map(|text| SuggestEntry {
                                            text,
                                            is_history: true,
                                        })
                                        .collect();
                                    if !recent.is_empty() {
                                        highlighted_idx.set(None);
                                        suggests.set(recent);
                                        show_suggest.set(true);
                                    }
                                } else if !suggests.peek().is_empty() {
                                    show_suggest.set(true);
                                }
                            }
                        },
                        oninput: {
                            let yt_base = ctx.yt.clone();
                            let store_base = ctx.store.clone();
                            move |e| {
                                let val = e.value();
                                query.set(val.clone());
                                let next_seq = *seq.peek() + 1;
                                seq.set(next_seq);
                                highlighted_idx.set(None);
                                let trimmed = val.trim().to_string();
                                if trimmed.is_empty() {
                                    let recent: Vec<SuggestEntry> = store_base
                                        .search_history("", 6)
                                        .into_iter()
                                        .map(|text| SuggestEntry {
                                            text,
                                            is_history: true,
                                        })
                                        .collect();
                                    let has = !recent.is_empty();
                                    suggests.set(recent);
                                    show_suggest.set(has);
                                    return;
                                }
                                if should_suppress_suggestions(&trimmed) {
                                    show_suggest.set(false);
                                    return;
                                }
                                let yt = yt_base.clone();
                                let store = store_base.clone();
                                spawn(async move {
                                    tokio::time::sleep(Duration::from_millis(220)).await;
                                    if *seq.peek() != next_seq {
                                        return;
                                    }
                                    let mut items: Vec<SuggestEntry> = store
                                        .search_history(&trimmed, 3)
                                        .into_iter()
                                        .map(|text| SuggestEntry {
                                            text,
                                            is_history: true,
                                        })
                                        .collect();
                                    if let Ok(remote) = yt.suggestions(&trimmed).await {
                                        for r in remote {
                                            if !items
                                                .iter()
                                                .any(|x| x.text.eq_ignore_ascii_case(&r))
                                            {
                                                items.push(SuggestEntry {
                                                    text: r,
                                                    is_history: false,
                                                });
                                            }
                                            if items.len() >= 8 {
                                                break;
                                            }
                                        }
                                    }
                                    if *seq.peek() == next_seq {
                                        let has = !items.is_empty();
                                        highlighted_idx.set(None);
                                        suggests.set(items);
                                        show_suggest.set(has);
                                    }
                                });
                            }
                        },
                    }
                    if !query().is_empty() {
                        button {
                            class: "icon-btn",
                            r#type: "button",
                            title: crate::i18n::tr(&ui_lang, "Clear search"),
                            style: "width: 28px; height: 28px; margin-right: 4px;",
                            onmousedown: move |e: MouseEvent| e.prevent_default(),
                            onclick: {
                                let store = ctx.store.clone();
                                move |_| {
                                    query.set(String::new());
                                    let next_seq = *seq.peek() + 1;
                                    seq.set(next_seq);
                                    highlighted_idx.set(None);
                                    let recent: Vec<SuggestEntry> = store
                                        .search_history("", 6)
                                        .into_iter()
                                        .map(|text| SuggestEntry {
                                            text,
                                            is_history: true,
                                        })
                                        .collect();
                                    let has = !recent.is_empty();
                                    suggests.set(recent);
                                    show_suggest.set(has);
                                    let _ = document::eval(
                                        "document.getElementById('yt-global-search')?.focus();",
                                    );
                                }
                            },
                            IconClose { size: 16 }
                        }
                    }
                    button {
                        class: "search-submit",
                        r#type: "submit",
                        title: crate::i18n::tr(&ui_lang, "Search"),
                        aria_label: crate::i18n::tr(&ui_lang, "Search"),
                        style: "display: inline-flex; align-items: center; justify-content: center;",
                        IconSearch { size: 18 }
                    }
                }
                if show_suggest() && !suggest_items.is_empty() {
                    div { class: "suggest-box",
                        for (sidx, s) in suggest_items.into_iter().enumerate() {
                            {
                                let is_active = active_suggest_idx == Some(sidx);
                                let bg_style = if is_active {
                                    "background: var(--bg-hover); display: flex; align-items: center; justify-content: space-between; gap: 8px; cursor: pointer;"
                                } else {
                                    "display: flex; align-items: center; justify-content: space-between; gap: 8px; cursor: pointer;"
                                };
                                let picked = s.text.clone();
                                let remove_q = s.text.clone();
                                let mut submit_pick = submit_search.clone();
                                let store_rm = ctx.store.clone();
                                rsx! {
                                    div {
                                        key: "{sidx}-{s.text}",
                                        class: "suggest-item",
                                        style: "{bg_style}",
                                        onmousedown: move |e: MouseEvent| e.prevent_default(),
                                        onclick: move |_| {
                                            query.set(picked.clone());
                                            submit_pick(picked.clone());
                                        },
                                        span {
                                            style: "display: flex; align-items: center; gap: 8px; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;",
                                            if s.is_history {
                                                span { style: "color: var(--text-muted); display: inline-flex; align-items: center;",
                                                    IconHistory { size: 15 }
                                                }
                                            }
                                            span { style: "overflow: hidden; text-overflow: ellipsis;", "{s.text}" }
                                        }
                                        if s.is_history {
                                            button {
                                                class: "icon-btn",
                                                r#type: "button",
                                                title: crate::i18n::tr(&ui_lang, "Remove from search history"),
                                                aria_label: crate::i18n::tr(&ui_lang, "Remove from search history"),
                                                style: "width: 24px; height: 24px; flex-shrink: 0; color: var(--text-muted);",
                                                onmousedown: move |e: MouseEvent| e.prevent_default(),
                                                onclick: move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    store_rm.search_history_remove(&remove_q);
                                                    let cur_q = query().trim().to_string();
                                                    let mut next_list: Vec<SuggestEntry> = suggests
                                                        .peek()
                                                        .iter()
                                                        .filter(|x| !(x.is_history && x.text == remove_q))
                                                        .cloned()
                                                        .collect();
                                                    if cur_q.is_empty() {
                                                        next_list = store_rm
                                                            .search_history("", 6)
                                                            .into_iter()
                                                            .map(|text| SuggestEntry {
                                                                text,
                                                                is_history: true,
                                                            })
                                                            .collect();
                                                    }
                                                    highlighted_idx.set(None);
                                                    let has = !next_list.is_empty();
                                                    suggests.set(next_list);
                                                    show_suggest.set(has);
                                                },
                                                IconClose { size: 14 }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "top-bar-actions",
                if show_notifs() || show_account_menu() {
                    div {
                        style: "position: fixed; inset: 0; z-index: 69;",
                        onclick: move |_| {
                            show_notifs.set(false);
                            show_account_menu.set(false);
                        },
                    }
                }

                button {
                    class: "icon-btn",
                    r#type: "button",
                    title: crate::i18n::tr(&ui_lang, "Create"),
                    aria_label: crate::i18n::tr(&ui_lang, "Create"),
                    onclick: move |_| {
                        let next_seq = *seq.peek() + 1;
                        seq.set(next_seq);
                        highlighted_idx.set(None);
                        show_suggest.set(false);
                        show_notifs.set(false);
                        show_account_menu.set(false);
                        nav.navigate(Route::studio("upload"));
                    },
                    IconVideoUpload {}
                    if active_uploads > 0 {
                        span { class: "badge-count", "{active_uploads}" }
                    }
                }

                button {
                    class: "icon-btn",
                    r#type: "button",
                    title: crate::i18n::tr(&ui_lang, "Playback queue"),
                    onclick: move |_| {
                        let next_seq = *seq.peek() + 1;
                        seq.set(next_seq);
                        highlighted_idx.set(None);
                        show_suggest.set(false);
                        show_notifs.set(false);
                        show_account_menu.set(false);
                        let cur = *player.show_queue.peek();
                        player.show_queue.set(!cur);
                    },
                    IconQueue {}
                    if queue_len > 0 {
                        span { class: "badge-count", "{queue_len}" }
                    }
                }

                if has_web {
                    button {
                        class: "icon-btn",
                        r#type: "button",
                        title: crate::i18n::tr(&ui_lang, "Notifications"),
                        aria_label: crate::i18n::tr(&ui_lang, "Notifications"),
                        onclick: {
                            let yt = ctx.yt.clone();
                            move |_| {
                                let next_seq = *seq.peek() + 1;
                                seq.set(next_seq);
                                highlighted_idx.set(None);
                                show_suggest.set(false);
                                show_account_menu.set(false);
                                let next_open = !*show_notifs.peek();
                                show_notifs.set(next_open);
                                let nseq = *notif_req_seq.peek() + 1;
                                notif_req_seq.set(nseq);
                                if next_open {
                                    auth.unseen_notifs.set(0);
                                    notifs_loading.set(true);
                                    notifs_loading_more.set(false);
                                    notifs_error.set(None);
                                    let yt = yt.clone();
                                    spawn(async move {
                                        match yt.notifications().await {
                                            Ok((items, cont)) => {
                                                if *notif_req_seq.peek() == nseq {
                                                    notifs.set(items);
                                                    notifs_cont.set(cont);
                                                    notifs_loading.set(false);
                                                }
                                            }
                                            Err(e) => {
                                                if *notif_req_seq.peek() == nseq {
                                                    notifs_error.set(Some(e.to_string()));
                                                    notifs_loading.set(false);
                                                }
                                            }
                                        }
                                    });
                                } else {
                                    notifs_loading.set(false);
                                    notifs_loading_more.set(false);
                                }
                            }
                        },
                        IconBell {}
                        if unseen_count > 0 {
                            span { class: "badge-count", "{unseen_count}" }
                        }
                    }
                }

                if !signed_in {
                    button {
                        class: "icon-btn mobile-only-btn",
                        r#type: "button",
                        title: crate::i18n::tr(&ui_lang, "Settings"),
                        aria_label: crate::i18n::tr(&ui_lang, "Settings"),
                        onclick: move |_| {
                            let next_seq = *seq.peek() + 1;
                            seq.set(next_seq);
                            highlighted_idx.set(None);
                            show_suggest.set(false);
                            show_notifs.set(false);
                            show_account_menu.set(false);
                            nav.navigate(Route::Settings);
                        },
                        IconSettings {}
                    }
                }

                if show_notifs() {
                    div { class: "dropdown-panel",
                        div {
                            style: "display: flex; align-items: center; justify-content: space-between; padding: 4px 6px 8px; border-bottom: 1px solid var(--border); margin-bottom: 6px; gap: 8px;",
                            span { style: "font-weight: 700;", {crate::i18n::tr(&ui_lang, "Notifications")} }
                            div { class: "row-gap", style: "gap: 4px;",
                                if notif_items.iter().any(|n| !n.is_read) {
                                    button {
                                        class: "btn",
                                        r#type: "button",
                                        style: "padding: 3px 8px; font-size: 12px;",
                                        onclick: {
                                            let yt = ctx.yt.clone();
                                            move |_| {
                                                let mut params_list = Vec::new();
                                                for entry in notifs.write().iter_mut() {
                                                    if !entry.is_read {
                                                        entry.is_read = true;
                                                        if let Some(p) = entry.record_click_params.clone() {
                                                            params_list.push(p);
                                                        }
                                                    }
                                                }
                                                auth.unseen_notifs.set(0);
                                                if !params_list.is_empty() {
                                                    let yt = yt.clone();
                                                    spawn(async move {
                                                        for params in params_list {
                                                            let _ = yt.mark_notification_read(&params).await;
                                                        }
                                                    });
                                                }
                                            }
                                        },
                                        {crate::i18n::tr(&ui_lang, "Mark all read")}
                                    }
                                }
                                button {
                                    class: "icon-btn",
                                    r#type: "button",
                                    title: crate::i18n::tr(&ui_lang, "Close"),
                                    aria_label: crate::i18n::tr(&ui_lang, "Close"),
                                    style: "width: 26px; height: 26px;",
                                    onclick: move |_| show_notifs.set(false),
                                    IconClose { size: 16 }
                                }
                            }
                        }

                        if notifs_loading() && notif_items.is_empty() {
                            div { class: "card-sub", style: "padding: 10px;", {crate::i18n::tr(&ui_lang, "Loading...")} }
                        } else if let Some(err) = notifs_error() && notif_items.is_empty() {
                            div { class: "status-box status-err", "{err}" }
                        } else if notif_items.is_empty() {
                            div { class: "card-sub", style: "padding: 10px;", {crate::i18n::tr(&ui_lang, "No notifications.")} }
                        } else {
                            if let Some(err) = notifs_error() {
                                div {
                                    class: "status-box status-err",
                                    style: "padding: 8px 10px; margin: 0 0 8px; font-size: 12px;",
                                    "{err}"
                                }
                            }
                            for (idx, item) in notif_items.into_iter().enumerate() {
                                {
                                    let target = item.target.clone();
                                    let fallback_vid = item.video_id.clone();
                                    let rcp = item.record_click_params.clone();
                                    let dismiss_tok = item.dismiss_token.clone();
                                    let item_id = item.id.clone();
                                    let was_read = item.is_read;
                                    let yt_read = ctx.yt.clone();
                                    let yt_mark = ctx.yt.clone();
                                    let yt_dismiss = ctx.yt.clone();
                                    let rcp_mark = rcp.clone();
                                    rsx! {
                                        div {
                                            key: "{idx}-{item.id}",
                                            class: if item.is_read { "notif-item" } else { "notif-item notif-unread" },
                                            style: "cursor: pointer; align-items: center;",
                                            onclick: move |_| {
                                                if !was_read {
                                                    if let Some(entry) = notifs.write().get_mut(idx) {
                                                        entry.is_read = true;
                                                    }
                                                    if let Some(params) = rcp.clone() {
                                                        let yt = yt_read.clone();
                                                        spawn(async move {
                                                            let _ = yt.mark_notification_read(&params).await;
                                                        });
                                                    }
                                                }
                                                show_notifs.set(false);
                                                match target.clone() {
                                                    Some(NotificationTarget::Video(vid)) => {
                                                        nav.navigate(Route::watch(vid, None));
                                                    }
                                                    Some(NotificationTarget::Short(sid)) => {
                                                        nav.navigate(Route::Shorts {
                                                            video_id: Some(sid),
                                                        });
                                                    }
                                                    Some(NotificationTarget::Channel(cid)) => {
                                                        nav.navigate(Route::Channel { channel_id: cid });
                                                    }
                                                    Some(NotificationTarget::Playlist(pid)) => {
                                                        nav.navigate(Route::Playlist {
                                                            playlist_id: pid,
                                                            is_local: false,
                                                        });
                                                    }
                                                    Some(NotificationTarget::Url(url)) => {
                                                        open_external_url(&url);
                                                    }
                                                    None => {
                                                        if let Some(vid) = fallback_vid.clone() {
                                                            nav.navigate(Route::watch(vid, None));
                                                        }
                                                    }
                                                }
                                            },
                                            if let Some(av) = &item.channel_avatar {
                                                img { class: "avatar-xs", src: "{av}", loading: "lazy" }
                                            }
                                            div { style: "flex: 1; min-width: 0;",
                                                div { style: "font-size: 13px; font-weight: 500;", "{item.title}" }
                                                if let Some(ts) = &item.sent_time {
                                                    div { class: "card-sub", "{ts}" }
                                                }
                                            }
                                            if let Some(th) = &item.thumbnail {
                                                img { class: "notif-thumb", src: "{th}", loading: "lazy" }
                                            }
                                            if !was_read {
                                                button {
                                                    class: "icon-btn",
                                                    r#type: "button",
                                                    title: crate::i18n::tr(&ui_lang, "Mark read"),
                                                    aria_label: crate::i18n::tr(&ui_lang, "Mark read"),
                                                    style: "width: 28px; height: 28px; flex-shrink: 0;",
                                                    onclick: move |e: MouseEvent| {
                                                        e.stop_propagation();
                                                        if let Some(entry) = notifs.write().get_mut(idx) {
                                                            entry.is_read = true;
                                                        }
                                                        if let Some(params) = rcp_mark.clone() {
                                                            let yt = yt_mark.clone();
                                                            spawn(async move {
                                                                let _ = yt.mark_notification_read(&params).await;
                                                            });
                                                        }
                                                    },
                                                    IconCheck { size: 15 }
                                                }
                                            }
                                            if let Some(dtok) = dismiss_tok {
                                                button {
                                                    class: "icon-btn",
                                                    r#type: "button",
                                                    title: crate::i18n::tr(&ui_lang, "Dismiss"),
                                                    aria_label: crate::i18n::tr(&ui_lang, "Dismiss"),
                                                    style: "width: 28px; height: 28px; flex-shrink: 0;",
                                                    onclick: move |e: MouseEvent| {
                                                        e.stop_propagation();
                                                        let removed = {
                                                            let mut list = notifs.write();
                                                            if !item_id.is_empty() {
                                                                list.iter().position(|n| n.id == item_id).map(|pos| (pos, list.remove(pos)))
                                                            } else if idx < list.len() {
                                                                Some((idx, list.remove(idx)))
                                                            } else {
                                                                None
                                                            }
                                                        };
                                                        let nseq = *notif_req_seq.peek();
                                                        let yt = yt_dismiss.clone();
                                                        let dtok = dtok.clone();
                                                        spawn(async move {
                                                            if let Err(err) = yt.dismiss_notification(&dtok).await
                                                                && *notif_req_seq.peek() == nseq
                                                            {
                                                                if let Some((pos, orig)) = removed {
                                                                    let mut list = notifs.write();
                                                                    let insert_at = pos.min(list.len());
                                                                    list.insert(insert_at, orig);
                                                                }
                                                                notifs_error.set(Some(err.to_string()));
                                                            }
                                                        });
                                                    },
                                                    IconClose { size: 14 }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if let Some(tok) = notifs_cont() {
                                div { class: "center-actions", style: "margin-top: 8px;",
                                    button {
                                        class: "btn",
                                        r#type: "button",
                                        disabled: notifs_loading_more(),
                                        onclick: {
                                            let yt = ctx.yt.clone();
                                            move |_| {
                                                let token = tok.clone();
                                                let nseq = *notif_req_seq.peek();
                                                notifs_loading_more.set(true);
                                                notifs_error.set(None);
                                                let yt = yt.clone();
                                                spawn(async move {
                                                    match yt.notifications_continue(&token).await {
                                                        Ok((more, next_cont)) => {
                                                            if *notif_req_seq.peek() == nseq {
                                                                notifs.write().extend(more);
                                                                notifs_cont.set(next_cont);
                                                            }
                                                        }
                                                        Err(e) => {
                                                            if *notif_req_seq.peek() == nseq {
                                                                notifs_error.set(Some(e.to_string()));
                                                            }
                                                        }
                                                    }
                                                    if *notif_req_seq.peek() == nseq {
                                                        notifs_loading_more.set(false);
                                                    }
                                                });
                                            }
                                        },
                                        if notifs_loading_more() {
                                            {crate::i18n::tr(&ui_lang, "Loading...")}
                                        } else {
                                            {crate::i18n::tr(&ui_lang, "Load more")}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if !signed_in {
                    button {
                        class: "btn btn-primary",
                        r#type: "button",
                        onclick: move |_| {
                            let next_seq = *seq.peek() + 1;
                            seq.set(next_seq);
                            highlighted_idx.set(None);
                            show_suggest.set(false);
                            show_notifs.set(false);
                            show_account_menu.set(false);
                            auth.open_add_account();
                        },
                        {crate::i18n::tr(&ui_lang, "Sign in")}
                    }
                } else {
                    button {
                        class: "avatar-btn",
                        r#type: "button",
                        title: crate::i18n::tr(&ui_lang, "Account"),
                        onclick: move |_| {
                            let next_seq = *seq.peek() + 1;
                            seq.set(next_seq);
                            highlighted_idx.set(None);
                            show_suggest.set(false);
                            show_notifs.set(false);
                            account_error.set(None);
                            let next_open = !*show_account_menu.peek();
                            show_account_menu.set(next_open);
                        },
                        if let Some(av) = account.as_ref().and_then(|a| a.avatar.as_ref()).filter(|s| !s.is_empty()) {
                            img { src: "{av}", alt: "Account" }
                        } else {
                            "{account_initial}"
                        }
                    }

                    if show_account_menu() {
                        div { class: "dropdown-panel",
                            {
                                let saved_accounts = (auth.accounts)();
                                let active_acc_id = (auth.active_account_id)();
                                rsx! {
                                    div {
                                        style: "display: flex; align-items: center; gap: 10px; padding: 6px 6px 10px; border-bottom: 1px solid var(--border); margin-bottom: 8px;",
                                        if let Some(av) = account.as_ref().and_then(|a| a.avatar.as_ref()).filter(|s| !s.is_empty()) {
                                            img { class: "avatar-sm", src: "{av}", alt: "Account" }
                                        } else {
                                            div {
                                                class: "avatar-btn",
                                                style: "flex-shrink: 0;",
                                                "{account_initial}"
                                            }
                                        }
                                        div { style: "flex: 1; min-width: 0;",
                                            div {
                                                style: "font-weight: 700; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;",
                                                "{account_name}"
                                            }
                                            if let Some(handle) = account.as_ref().and_then(|a| a.handle.as_ref()).filter(|h| !h.is_empty()) {
                                                div { class: "card-sub", "{handle}" }
                                            }
                                            if let Some(email) = account.as_ref().and_then(|a| a.email.as_ref()).filter(|e| !e.is_empty()) {
                                                div { class: "card-sub", "{email}" }
                                            }
                                            div { class: "row-gap", style: "gap: 6px; margin-top: 6px;",
                                                if has_web {
                                                    span {
                                                        class: "account-badge",
                                                        {crate::i18n::tr(&ui_lang, "Browser session")}
                                                    }
                                                }
                                                if has_tv {
                                                    span {
                                                        class: "account-badge",
                                                        {crate::i18n::tr(&ui_lang, "Device link")}
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if saved_accounts.len() > 1 {
                                        div {
                                            style: "padding: 0 4px 8px; border-bottom: 1px solid var(--border); margin-bottom: 8px;",
                                            div {
                                                class: "sidebar-section-title",
                                                style: "padding: 2px 6px 6px;",
                                                {crate::i18n::tr(&ui_lang, "Switch account")}
                                            }
                                            for acc in saved_accounts.iter().cloned() {
                                                {
                                                    let acc_id = acc.id.clone();
                                                    let is_current = active_acc_id.as_deref() == Some(acc_id.as_str());
                                                    let (disp_name, disp_sub, disp_av, disp_init) =
                                                        crate::account_ops::saved_account_display(&acc);
                                                    let ctx_sw = ctx.clone();
                                                    rsx! {
                                                        button {
                                                            class: "popover-item",
                                                            r#type: "button",
                                                            disabled: account_busy(),
                                                            onclick: move |_| {
                                                                if is_current {
                                                                    show_account_menu.set(false);
                                                                    return;
                                                                }
                                                                account_busy.set(true);
                                                                account_error.set(None);
                                                                let next_nseq = *notif_req_seq.peek() + 1;
                                                                notif_req_seq.set(next_nseq);
                                                                notifs.set(Vec::new());
                                                                notifs_cont.set(None);
                                                                notifs_error.set(None);
                                                                notifs_loading.set(false);
                                                                notifs_loading_more.set(false);
                                                                let ctx_sw = ctx_sw.clone();
                                                                let target_id = acc_id.clone();
                                                                spawn(async move {
                                                                    match crate::account_ops::switch_to_account(
                                                                        &ctx_sw,
                                                                        auth,
                                                                        nav,
                                                                        &target_id,
                                                                    )
                                                                    .await
                                                                    {
                                                                        Ok(()) => show_account_menu.set(false),
                                                                        Err(e) => account_error.set(Some(e)),
                                                                    }
                                                                    account_busy.set(false);
                                                                });
                                                            },
                                                            div { style: "display: flex; align-items: center; gap: 8px; min-width: 0;",
                                                                if let Some(av) = &disp_av {
                                                                    img { class: "avatar-xs", src: "{av}", loading: "lazy" }
                                                                } else {
                                                                    div {
                                                                        class: "avatar-xs",
                                                                        style: "display: inline-flex; align-items: center; justify-content: center; font-size: 11px; font-weight: 700;",
                                                                        "{disp_init}"
                                                                    }
                                                                }
                                                                div { style: "min-width: 0; text-align: left;",
                                                                    div { style: "font-size: 13px; font-weight: 500; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;", "{disp_name}" }
                                                                    if let Some(sub) = &disp_sub {
                                                                        div { class: "card-sub", style: "font-size: 11px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;", "{sub}" }
                                                                    }
                                                                }
                                                            }
                                                            if is_current {
                                                                span { style: "color: var(--info); display: inline-flex; align-items: center;",
                                                                    IconCheck { size: 16 }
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

                            if channels.len() > 1 {
                                div {
                                    style: "padding: 0 4px 8px; border-bottom: 1px solid var(--border); margin-bottom: 8px;",
                                    div {
                                        class: "sidebar-section-title",
                                        style: "padding: 2px 6px 6px;",
                                        {crate::i18n::tr(&ui_lang, "Switch channel")}
                                    }
                                    for ch in channels {
                                        {
                                            let page_id = ch.page_id.clone();
                                            let session_index = ch.session_index;
                                            let yt = ctx.yt.clone();
                                            let store = ctx.store.clone();
                                            rsx! {
                                                button {
                                                    class: "popover-item",
                                                    r#type: "button",
                                                    disabled: account_busy() || !has_web,
                                                    onclick: move |_| {
                                                        account_busy.set(true);
                                                        account_error.set(None);
                                                        let yt = yt.clone();
                                                        let store = store.clone();
                                                        let page_id = page_id.clone();
                                                        spawn(async move {
                                                            match yt.switch_channel(page_id, session_index).await {
                                                                Ok(_) => {
                                                                    let next_nseq = *notif_req_seq.peek() + 1;
                                                                    notif_req_seq.set(next_nseq);
                                                                    notifs.set(Vec::new());
                                                                    notifs_cont.set(None);
                                                                    notifs_error.set(None);
                                                                    notifs_loading.set(false);
                                                                    notifs_loading_more.set(false);
                                                                    yt.clear_stream_cache();
                                                                    store.clear_caches();
                                                                    auth.unseen_notifs.set(0);
                                                                    auth.refresh_from_client(&yt, &store);
                                                                    nav.bump_subs();
                                                                    if yt.has_web_auth()
                                                                        && let Ok(cnt) = yt.unseen_notification_count().await
                                                                    {
                                                                        auth.unseen_notifs.set(cnt);
                                                                    }
                                                                    {
                                                                        let yt_pl = yt.clone();
                                                                        let store_pl = store.clone();
                                                                        let mut nav_pl = nav;
                                                                        spawn(async move {
                                                                            if crate::playlist_sync::sync_playlists_with_cloud(
                                                                                &yt_pl,
                                                                                &store_pl,
                                                                                false,
                                                                            )
                                                                            .await
                                                                            .is_ok()
                                                                            {
                                                                                nav_pl.bump_playlists();
                                                                            }
                                                                        });
                                                                    }
                                                                    show_account_menu.set(false);
                                                                }
                                                                Err(e) => {
                                                                    account_error.set(Some(e.to_string()));
                                                                }
                                                            }
                                                            account_busy.set(false);
                                                        });
                                                    },
                                                    div { style: "display: flex; align-items: center; gap: 8px; min-width: 0;",
                                                        if let Some(av) = &ch.avatar {
                                                            img { class: "avatar-xs", src: "{av}", loading: "lazy" }
                                                        }
                                                        div { style: "min-width: 0; text-align: left;",
                                                            div { style: "font-size: 13px; font-weight: 500; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;", "{ch.name}" }
                                                            if let Some(sub) = ch.subscriber_text.as_deref().or(ch.handle.as_deref()) {
                                                                div { class: "card-sub", style: "font-size: 11px;", "{sub}" }
                                                            }
                                                        }
                                                    }
                                                    if ch.selected {
                                                        span { style: "color: var(--info); display: inline-flex; align-items: center;",
                                                            IconCheck { size: 16 }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if let Some(status) = sync_status {
                                div {
                                    class: "card-sub",
                                    style: "padding: 4px 10px 8px; color: var(--info);",
                                    "{status}"
                                }
                            }
                            if let Some(err) = account_error() {
                                div {
                                    class: "status-box status-err",
                                    style: "padding: 8px 10px; margin: 0 0 8px; font-size: 12px;",
                                    "{err}"
                                }
                            }

                            button {
                                class: "popover-item",
                                r#type: "button",
                                disabled: account_busy(),
                                onclick: {
                                    let yt = ctx.yt.clone();
                                    let store = ctx.store.clone();
                                    let sync_msg = crate::i18n::tr(&ui_lang, "Syncing...").to_string();
                                    move |_| {
                                        account_busy.set(true);
                                        account_error.set(None);
                                        auth.sync_status.set(Some(sync_msg.clone()));
                                        let yt = yt.clone();
                                        let store = store.clone();
                                        spawn(async move {
                                            let push_pl = yt.has_web_auth();
                                            let (subs_res, hist_res, search_res, pl_res) = futures_util::join!(
                                                yt.subscribed_channels(),
                                                yt.remote_history(),
                                                yt.remote_search_history(),
                                                crate::playlist_sync::sync_playlists_with_cloud(&yt, &store, push_pl),
                                            );
                                            let mut added_subs = 0usize;
                                            let mut added_hist = 0usize;
                                            let mut added_search = 0usize;
                                            let mut synced_pls = 0usize;
                                            let mut errors = Vec::new();

                                            match subs_res {
                                                Ok(channels) => {
                                                    if yt.has_web_auth() && !channels.is_empty() {
                                                        let (added, _) = store.reconcile_remote_subscriptions(&channels);
                                                        added_subs = added;
                                                    } else {
                                                        added_subs = store.merge_remote_subscriptions(&channels);
                                                    }
                                                }
                                                Err(e) => errors.push(e.to_string()),
                                            }
                                            match hist_res {
                                                Ok(page) => {
                                                    let videos: Vec<VideoItem> = page
                                                        .items
                                                        .iter()
                                                        .filter_map(|it| it.as_video().cloned())
                                                        .collect();
                                                    added_hist = store.merge_remote_history(&videos);
                                                }
                                                Err(e) => errors.push(e.to_string()),
                                            }
                                            match search_res {
                                                Ok(queries) => {
                                                    added_search = store.merge_remote_search_history(&queries);
                                                }
                                                Err(e) => errors.push(e.to_string()),
                                            }
                                            match pl_res {
                                                Ok(report) => {
                                                    synced_pls = report.pulled_playlists
                                                        + report.pushed_playlists;
                                                }
                                                Err(e) => errors.push(e),
                                            }

                                            if errors.len() == 4 {
                                                auth.sync_status.set(None);
                                                account_error.set(Some(
                                                    errors.into_iter().next().unwrap_or_else(|| "Sync failed".into()),
                                                ));
                                            } else {
                                                if !errors.is_empty() {
                                                    account_error.set(Some(format!(
                                                        "Partial sync: {}",
                                                        errors.join("; ")
                                                    )));
                                                }
                                                let mut parts = vec![
                                                    format!("+{added_subs} subs"),
                                                    format!("+{added_hist} history"),
                                                ];
                                                if added_search > 0 {
                                                    parts.push(format!("+{added_search} searches"));
                                                }
                                                if synced_pls > 0 {
                                                    parts.push(format!("+{synced_pls} playlists"));
                                                }
                                                let summary = format!("Synced {}", parts.join(", "));
                                                auth.sync_status.set(Some(summary));
                                                nav.bump_subs();
                                                nav.bump_playlists();
                                                let next_ver = *auth.version.peek() + 1;
                                                auth.version.set(next_ver);
                                            }
                                            account_busy.set(false);
                                        });
                                    }
                                },
                                span { {if account_busy() { crate::i18n::tr(&ui_lang, "Syncing...") } else { crate::i18n::tr(&ui_lang, "Sync account") }} }
                            }

                            button {
                                class: "popover-item",
                                r#type: "button",
                                onclick: move |_| {
                                    show_account_menu.set(false);
                                    nav.navigate(Route::studio("videos"));
                                },
                                span { {crate::i18n::tr(&ui_lang, "Studio")} }
                            }

                            button {
                                class: "popover-item",
                                r#type: "button",
                                onclick: move |_| {
                                    show_account_menu.set(false);
                                    nav.navigate(Route::Settings);
                                },
                                span { {crate::i18n::tr(&ui_lang, "Settings")} }
                            }

                            if !has_web || !has_tv {
                                button {
                                    class: "popover-item",
                                    r#type: "button",
                                    disabled: account_busy(),
                                    onclick: move |_| {
                                        show_account_menu.set(false);
                                        auth.open_connect_method();
                                    },
                                    span { {crate::i18n::tr(&ui_lang, "Connect another method")} }
                                }
                            }

                            button {
                                class: "popover-item",
                                r#type: "button",
                                disabled: account_busy(),
                                onclick: move |_| {
                                    show_account_menu.set(false);
                                    auth.open_add_account();
                                },
                                span { style: "display: inline-flex; align-items: center; gap: 6px;",
                                    IconPlus { size: 15 }
                                    span { {crate::i18n::tr(&ui_lang, "Add account")} }
                                }
                            }

                            if has_web && has_tv {
                                button {
                                    class: "popover-item",
                                    r#type: "button",
                                    disabled: account_busy(),
                                    onclick: {
                                        let yt = ctx.yt.clone();
                                        let store = ctx.store.clone();
                                        move |_| {
                                            account_busy.set(true);
                                            account_error.set(None);
                                            let yt = yt.clone();
                                            let store = store.clone();
                                            spawn(async move {
                                                match yt.disconnect_web().await {
                                                    Ok(()) => {
                                                        let next_nseq = *notif_req_seq.peek() + 1;
                                                        notif_req_seq.set(next_nseq);
                                                        yt.clear_stream_cache();
                                                        store.clear_caches();
                                                        notifs.set(Vec::new());
                                                        notifs_cont.set(None);
                                                        notifs_error.set(None);
                                                        notifs_loading.set(false);
                                                        notifs_loading_more.set(false);
                                                        auth.sync_status.set(None);
                                                        auth.refresh_from_client(&yt, &store);
                                                        nav.bump_subs();
                                                        show_account_menu.set(false);
                                                    }
                                                    Err(e) => {
                                                        account_error.set(Some(e.to_string()));
                                                    }
                                                }
                                                account_busy.set(false);
                                            });
                                        }
                                    },
                                    span { {crate::i18n::tr(&ui_lang, "Disconnect Browser")} }
                                }
                                button {
                                    class: "popover-item",
                                    r#type: "button",
                                    disabled: account_busy(),
                                    onclick: {
                                        let yt = ctx.yt.clone();
                                        let store = ctx.store.clone();
                                        move |_| {
                                            account_busy.set(true);
                                            account_error.set(None);
                                            let yt = yt.clone();
                                            let store = store.clone();
                                            spawn(async move {
                                                match yt.disconnect_tv().await {
                                                    Ok(()) => {
                                                        yt.clear_stream_cache();
                                                        auth.refresh_from_client(&yt, &store);
                                                        nav.bump_subs();
                                                        show_account_menu.set(false);
                                                    }
                                                    Err(e) => {
                                                        account_error.set(Some(e.to_string()));
                                                    }
                                                }
                                                account_busy.set(false);
                                            });
                                        }
                                    },
                                    span { {crate::i18n::tr(&ui_lang, "Disconnect TV")} }
                                }
                            }

                            button {
                                class: "popover-item",
                                r#type: "button",
                                disabled: account_busy(),
                                onclick: {
                                    let ctx_out = ctx.clone();
                                    move |_| {
                                        account_busy.set(true);
                                        account_error.set(None);
                                        let next_nseq = *notif_req_seq.peek() + 1;
                                        notif_req_seq.set(next_nseq);
                                        notifs.set(Vec::new());
                                        notifs_cont.set(None);
                                        notifs_error.set(None);
                                        notifs_loading.set(false);
                                        notifs_loading_more.set(false);
                                        let ctx_out = ctx_out.clone();
                                        let active_id = auth.active_account_id.peek().clone();
                                        spawn(async move {
                                            if let Some(id) = active_id {
                                                crate::account_ops::sign_out_account(&ctx_out, auth, nav, &id).await;
                                            } else {
                                                let _ = ctx_out.yt.sign_out().await;
                                                ctx_out.yt.clear_stream_cache();
                                                ctx_out.store.clear_caches();
                                                ctx_out.proxy.clear_remote_entries();
                                                auth.sync_status.set(None);
                                                auth.refresh_from_client(&ctx_out.yt, &ctx_out.store);
                                                nav.bump_subs();
                                            }
                                            account_busy.set(false);
                                            show_account_menu.set(false);
                                        });
                                    }
                                },
                                span { {crate::i18n::tr(&ui_lang, "Sign out")} }
                            }
                            if auth.accounts.read().len() > 1 {
                                button {
                                    class: "popover-item",
                                    r#type: "button",
                                    disabled: account_busy(),
                                    onclick: {
                                        let ctx_out = ctx.clone();
                                        move |_| {
                                            account_busy.set(true);
                                            account_error.set(None);
                                            let next_nseq = *notif_req_seq.peek() + 1;
                                            notif_req_seq.set(next_nseq);
                                            notifs.set(Vec::new());
                                            notifs_cont.set(None);
                                            notifs_error.set(None);
                                            notifs_loading.set(false);
                                            notifs_loading_more.set(false);
                                            let ctx_out = ctx_out.clone();
                                            spawn(async move {
                                                crate::account_ops::sign_out_all_accounts(&ctx_out, auth, nav).await;
                                                account_busy.set(false);
                                                show_account_menu.set(false);
                                            });
                                        }
                                    },
                                    span { {crate::i18n::tr(&ui_lang, "Sign out all")} }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn Sidebar() -> Element {
    let ctx = use_context::<AppContext>();
    let mut nav = use_context::<NavState>();
    let auth = use_context::<AuthState>();
    let mut show_all_subs = use_signal(|| false);

    let cur = nav.current();
    let _auth_ver = (auth.version)();
    let _subs_ver = (nav.subs_ver)();
    let _pl_ver = (nav.playlists_ver)();
    let signed_in = (auth.signed_in)();
    let has_web = (auth.has_web)();
    let collapsed = (nav.sidebar_collapsed)();
    let ui_lang = nav.settings.read().ui_language.clone();

    let all_subs = ctx.store.subscriptions();
    let total_subs = all_subs.len();
    let subs: Vec<_> = if show_all_subs() {
        all_subs
    } else {
        all_subs.into_iter().take(12).collect()
    };

    let local_playlists = ctx.store.playlists();
    let local_wl_id = local_playlists
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case("Watch later"))
        .map(|p| p.id.to_string());
    let local_fav_id = local_playlists
        .iter()
        .find(|p| p.protected && p.name == "Favorites")
        .or_else(|| {
            local_playlists
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case("Favorites"))
        })
        .map(|p| p.id.to_string());

    let (wl_target_id, wl_is_local) = if has_web {
        (Some("WL".to_string()), false)
    } else {
        (local_wl_id, true)
    };
    let (liked_target_id, liked_is_local) = if signed_in {
        (Some("LL".to_string()), false)
    } else {
        (local_fav_id, true)
    };

    let wl_active = wl_target_id.as_ref().is_some_and(|id| {
        matches!(
            &cur,
            Route::Playlist { playlist_id, is_local } if playlist_id == id && *is_local == wl_is_local
        )
    });
    let liked_active = liked_target_id.as_ref().is_some_and(|id| {
        matches!(
            &cur,
            Route::Playlist { playlist_id, is_local } if playlist_id == id && *is_local == liked_is_local
        )
    });

    rsx! {
        aside { class: if collapsed { "sidebar collapsed" } else { "sidebar" },
            button {
                class: if matches!(cur, Route::Home) { "nav-item active" } else { "nav-item" },
                title: crate::i18n::tr(&ui_lang, "Home"),
                onclick: move |_| {
                    if matches!(nav.current(), Route::Home) {
                        scroll_main_to_top();
                        nav.bump_home_refresh();
                    } else {
                        nav.navigate(Route::Home);
                    }
                },
                IconHome {}
                span { {crate::i18n::tr(&ui_lang, "Home")} }
            }
            button {
                class: if matches!(cur, Route::Shorts { .. }) { "nav-item active" } else { "nav-item" },
                title: crate::i18n::tr(&ui_lang, "Shorts"),
                onclick: move |_| nav.navigate(Route::Shorts { video_id: None }),
                IconShorts {}
                span { {crate::i18n::tr(&ui_lang, "Shorts")} }
            }
            button {
                class: if matches!(cur, Route::Subscriptions) { "nav-item active" } else { "nav-item" },
                title: crate::i18n::tr(&ui_lang, "Subscriptions"),
                onclick: move |_| nav.navigate(Route::Subscriptions),
                IconSubscriptions {}
                span { {crate::i18n::tr(&ui_lang, "Subscriptions")} }
            }

            div { class: "sidebar-divider" }
            div { class: "sidebar-section-title", {crate::i18n::tr(&ui_lang, "You")} }

            button {
                class: if matches!(&cur, Route::Library { tab } if tab == "history") { "nav-item active" } else { "nav-item" },
                title: crate::i18n::tr(&ui_lang, "History"),
                onclick: move |_| nav.navigate(Route::library_history()),
                IconHistory {}
                span { {crate::i18n::tr(&ui_lang, "History")} }
            }
            button {
                class: if matches!(&cur, Route::Library { tab } if tab == "playlists" || tab == "saved") { "nav-item active" } else { "nav-item" },
                title: crate::i18n::tr(&ui_lang, "Playlists"),
                onclick: move |_| nav.navigate(Route::Library { tab: "playlists".into() }),
                IconPlaylists {}
                span { {crate::i18n::tr(&ui_lang, "Playlists")} }
            }
            if let Some(wl_id) = wl_target_id {
                button {
                    class: if wl_active { "nav-item active" } else { "nav-item" },
                    title: crate::i18n::tr(&ui_lang, "Watch Later"),
                    onclick: move |_| nav.navigate(Route::Playlist {
                        playlist_id: wl_id.clone(),
                        is_local: wl_is_local,
                    }),
                    IconWatchLater {}
                    span { {crate::i18n::tr(&ui_lang, "Watch Later")} }
                }
            }
            if let Some(liked_id) = liked_target_id {
                button {
                    class: if liked_active { "nav-item active" } else { "nav-item" },
                    title: if signed_in {
                        crate::i18n::tr(&ui_lang, "Liked Videos")
                    } else {
                        crate::i18n::tr(&ui_lang, "Favorites")
                    },
                    onclick: move |_| nav.navigate(Route::Playlist {
                        playlist_id: liked_id.clone(),
                        is_local: liked_is_local,
                    }),
                    IconLiked {}
                    span {
                        if signed_in {
                            {crate::i18n::tr(&ui_lang, "Liked Videos")}
                        } else {
                            {crate::i18n::tr(&ui_lang, "Favorites")}
                        }
                    }
                }
            }
            button {
                class: if matches!(cur, Route::Studio { .. }) { "nav-item active" } else { "nav-item" },
                title: crate::i18n::tr(&ui_lang, "Studio"),
                onclick: move |_| nav.navigate(Route::studio("videos")),
                IconStudio {}
                span { {crate::i18n::tr(&ui_lang, "Studio")} }
            }
            button {
                class: if matches!(cur, Route::Downloads) { "nav-item active" } else { "nav-item" },
                title: crate::i18n::tr(&ui_lang, "Downloads"),
                onclick: move |_| nav.navigate(Route::Downloads),
                IconDownloads {}
                span { {crate::i18n::tr(&ui_lang, "Downloads")} }
            }
            button {
                class: if matches!(cur, Route::Settings) { "nav-item active" } else { "nav-item" },
                title: crate::i18n::tr(&ui_lang, "Settings"),
                onclick: move |_| nav.navigate(Route::Settings),
                IconSettings {}
                span { {crate::i18n::tr(&ui_lang, "Settings")} }
            }

            if !subs.is_empty() {
                div { class: "sidebar-divider" }
                div { class: "sidebar-section-title", {crate::i18n::tr(&ui_lang, "Subscriptions")} }
                for sub in subs {
                    {
                        let cid = sub.channel_id.clone();
                        let cid_click = cid.clone();
                        let is_active = matches!(&cur, Route::Channel { channel_id } if channel_id == &cid);
                        let initial = sub
                            .name
                            .trim()
                            .chars()
                            .next()
                            .map(|c| c.to_uppercase().to_string())
                            .unwrap_or_else(|| "C".to_string());
                        rsx! {
                            button {
                                key: "{cid}",
                                class: if is_active { "sidebar-sub-item active" } else { "sidebar-sub-item" },
                                style: if is_active { "background: var(--btn-bg); font-weight: 600;" } else { "" },
                                title: "{sub.name}",
                                onclick: move |_| nav.navigate(Route::Channel { channel_id: cid_click.clone() }),
                                if let Some(av) = &sub.avatar {
                                    img { class: "avatar-xs", src: "{av}", loading: "lazy" }
                                } else {
                                    span {
                                        class: "avatar-xs",
                                        style: "display: inline-flex; align-items: center; justify-content: center; font-size: 11px; font-weight: 700;",
                                        "{initial}"
                                    }
                                }
                                span { class: "sidebar-sub-text", style: "overflow: hidden; text-overflow: ellipsis;", "{sub.name}" }
                            }
                        }
                    }
                }
                if total_subs > 12 {
                    button {
                        class: "sidebar-sub-item sidebar-show-more",
                        style: "color: var(--text-muted);",
                        onclick: move |_| {
                            let cur_show = *show_all_subs.peek();
                            show_all_subs.set(!cur_show);
                        },
                        span { class: "sidebar-sub-text",
                            if show_all_subs() {
                                {crate::i18n::tr(&ui_lang, "Show less")}
                            } else {
                                {format!("{} ({})", crate::i18n::tr(&ui_lang, "Show more"), total_subs - 12)}
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn MobileNav() -> Element {
    let mut nav = use_context::<NavState>();
    let cur = nav.current();
    let ui_lang = nav.settings.read().ui_language.clone();

    rsx! {
        nav { class: "mobile-nav",
            button {
                class: if matches!(cur, Route::Home) { "mobile-nav-btn active" } else { "mobile-nav-btn" },
                onclick: move |_| {
                    if matches!(nav.current(), Route::Home) {
                        scroll_main_to_top();
                        nav.bump_home_refresh();
                    } else {
                        nav.navigate(Route::Home);
                    }
                },
                IconHome { size: 20 }
                span { {crate::i18n::tr(&ui_lang, "Home")} }
            }
            button {
                class: if matches!(cur, Route::Shorts { .. }) { "mobile-nav-btn active" } else { "mobile-nav-btn" },
                onclick: move |_| nav.navigate(Route::Shorts { video_id: None }),
                IconShorts { size: 20 }
                span { {crate::i18n::tr(&ui_lang, "Shorts")} }
            }
            button {
                class: if matches!(cur, Route::Subscriptions) { "mobile-nav-btn active" } else { "mobile-nav-btn" },
                onclick: move |_| nav.navigate(Route::Subscriptions),
                IconSubscriptions { size: 20 }
                span { {crate::i18n::tr(&ui_lang, "Subs")} }
            }
            button {
                class: if matches!(cur, Route::Library { .. }) { "mobile-nav-btn active" } else { "mobile-nav-btn" },
                onclick: move |_| nav.navigate(Route::library_history()),
                IconPlaylists { size: 20 }
                span { {crate::i18n::tr(&ui_lang, "Library")} }
            }
            button {
                class: if matches!(cur, Route::Downloads) { "mobile-nav-btn active" } else { "mobile-nav-btn" },
                onclick: move |_| nav.navigate(Route::Downloads),
                IconDownloads { size: 20 }
                span { {crate::i18n::tr(&ui_lang, "Downloads")} }
            }
        }
    }
}
