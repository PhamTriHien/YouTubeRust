use crate::state::{AppContext, AuthState, NavState, PlayerState, Route};
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::time::Duration;
use yt_core::{
    NotificationItem, NotificationTarget, ResolvedUrl, SearchFilter,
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

const MAX_NOTIF_ITEMS: usize = 60;

pub(crate) fn stop_infinite_observer(sentinel_id: &str) {
    let id_json = serde_json::to_string(sentinel_id).unwrap_or_else(|_| "\"\"".into());
    let _ = document::eval(&format!(
        "(() => {{ const k = '__ytInf_' + {id_json}; if (typeof window[k] === 'function') {{ try {{ window[k](); }} catch (_) {{}} window[k] = null; }} }})();"
    ));
}

pub(crate) fn observe_infinite_sentinel(sentinel_id: &str) -> document::Eval {
    let id_json = serde_json::to_string(sentinel_id).unwrap_or_else(|_| "\"\"".into());
    document::eval(&format!(
        r#"await new Promise((resolve) => {{
            const id = {id_json};
            const key = '__ytInf_' + id;
            if (typeof window[key] === 'function') {{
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
                if (rafId) {{ cancelAnimationFrame(rafId); rafId = 0; }}
                if (timerId) {{ clearTimeout(timerId); timerId = 0; }}
                if (io) {{ try {{ io.disconnect(); }} catch (_) {{}} io = null; }}
                if (rootEl) {{ rootEl.removeEventListener('scroll', check); rootEl = null; }}
                window.removeEventListener('resize', check);
                if (window[key] === stop) window[key] = null;
            }};
            const finish = (hit) => {{
                if (done) return;
                done = true;
                cleanup();
                try {{ dioxus.send(hit); }} catch (_) {{}}
                resolve();
            }};
            const stop = () => finish(false);
            const fire = () => finish(true);
            const check = () => {{
                if (done) return;
                const sentinel = document.getElementById(id);
                const root = document.getElementById('yt-main-scroll');
                if (!sentinel || !root) {{
                    finish(false);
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
                        finish(false);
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
                }} else {{
                    root.addEventListener('scroll', check, {{ passive: true }});
                    window.addEventListener('resize', check, {{ passive: true }});
                }}
                rafId = requestAnimationFrame(check);
            }};
            window[key] = stop;
            attach();
        }});"#
    ))
}

fn is_youtube_host(host: &str) -> bool {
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

fn normalize_youtube_input(trimmed: &str) -> Option<String> {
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
        ResolvedUrl::Playlist(playlist_id) => nav.navigate(Route::Playlist { playlist_id }),
    }
}

#[derive(Clone, PartialEq, Eq)]
struct SuggestEntry {
    text: String,
    is_history: bool,
}

fn cloud_recent_suggestions(auth: AuthState, filter: &str, limit: usize) -> Vec<SuggestEntry> {
    if !*auth.signed_in.peek() {
        return Vec::new();
    }
    let needle = filter.trim().to_lowercase();
    auth.cloud_search_history
        .peek()
        .iter()
        .filter(|q| needle.is_empty() || q.to_lowercase().contains(&needle))
        .take(limit)
        .cloned()
        .map(|text| SuggestEntry {
            text,
            is_history: true,
        })
        .collect()
}

#[component]
fn QueueNavButton(ui_lang: String, on_open: EventHandler<()>) -> Element {
    let player = use_context::<PlayerState>();
    let queue_len = player.queue.read().len();
    rsx! {
        button {
            class: "icon-btn",
            r#type: "button",
            title: crate::i18n::tr(&ui_lang, "Playback queue"),
            onclick: move |_| on_open.call(()),
            IconQueue {}
            if queue_len > 0 {
                span { class: "badge-count", "{queue_len}" }
            }
        }
    }
}

#[component]
fn NotifNavButton(ui_lang: String, on_toggle: EventHandler<()>) -> Element {
    let auth = use_context::<AuthState>();
    let unseen_count = (auth.unseen_notifs)();
    rsx! {
        button {
            class: "icon-btn",
            r#type: "button",
            title: crate::i18n::tr(&ui_lang, "Notifications"),
            aria_label: crate::i18n::tr(&ui_lang, "Notifications"),
            onclick: move |_| on_toggle.call(()),
            IconBell {}
            if unseen_count > 0 {
                span { class: "badge-count", "{unseen_count}" }
            }
        }
    }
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
        if !show_notifs() {
            let needs_reset = !notifs.peek().is_empty()
                || notifs.peek().capacity() > 0
                || notifs_cont.peek().is_some()
                || *notifs_loading.peek()
                || *notifs_loading_more.peek()
                || notifs_error.peek().is_some();
            if needs_reset {
                let next_nseq = *notif_req_seq.peek() + 1;
                notif_req_seq.set(next_nseq);
                notifs.set(Vec::new());
                notifs_cont.set(None);
                notifs_loading.set(false);
                notifs_loading_more.set(false);
                notifs_error.set(None);
            }
        }
    });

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
            nav.mobile_search_open.set(false);
        }
    });

    use_effect(move || {
        let route = nav.current();
        if let Route::Search { query: q, .. } = &route
            && *query.peek() != *q
        {
            query.set(q.clone());
            suggests.write().clear();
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
        nav.mobile_search_open.set(false);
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
            nav.mobile_search_open.set(false);

            if let Some(normalized) = normalize_youtube_input(&trimmed) {
                if let Some(resolved) = parse_youtube_url(&normalized) {
                    navigate_resolved(&mut nav, resolved);
                    return;
                }
                let yt = ctx.yt.clone();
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
                                auth.record_cloud_search_query(&fallback_q);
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

            auth.record_cloud_search_query(&trimmed);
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
    let active_uploads = (auth.active_uploads)();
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
        header { class: if (nav.mobile_search_open)() { "top-bar mobile-search-active" } else { "top-bar" },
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
            button {
                class: "icon-btn mobile-search-close",
                r#type: "button",
                title: crate::i18n::tr(&ui_lang, "Close"),
                aria_label: crate::i18n::tr(&ui_lang, "Close"),
                onclick: move |_| {
                    let next_seq = *seq.peek() + 1;
                    seq.set(next_seq);
                    highlighted_idx.set(None);
                    show_suggest.set(false);
                    nav.mobile_search_open.set(false);
                },
                IconBack {}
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
                                    nav.mobile_search_open.set(false);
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
                            let yt_focus = ctx.yt.clone();
                            move |_| {
                                show_notifs.set(false);
                                show_account_menu.set(false);
                                if query().trim().is_empty() {
                                    let recent = cloud_recent_suggestions(auth, "", 6);
                                    if !recent.is_empty() {
                                        highlighted_idx.set(None);
                                        suggests.set(recent);
                                        show_suggest.set(true);
                                    } else if *auth.signed_in.peek()
                                        && auth.cloud_search_history.peek().is_empty()
                                    {
                                        let req_seq = *seq.peek();
                                        let yt = yt_focus.clone();
                                        spawn(async move {
                                            if crate::playlist_sync::refresh_cloud_search_history(&yt, auth)
                                                .await
                                                .is_ok()
                                                && *seq.peek() == req_seq
                                                && query().trim().is_empty()
                                            {
                                                let recent = cloud_recent_suggestions(auth, "", 6);
                                                if !recent.is_empty() {
                                                    highlighted_idx.set(None);
                                                    suggests.set(recent);
                                                    show_suggest.set(true);
                                                }
                                            }
                                        });
                                    }
                                } else if !suggests.peek().is_empty() {
                                    show_suggest.set(true);
                                }
                            }
                        },
                        oninput: {
                            let yt_base = ctx.yt.clone();
                            move |e| {
                                let val = e.value();
                                query.set(val.clone());
                                let next_seq = *seq.peek() + 1;
                                seq.set(next_seq);
                                highlighted_idx.set(None);
                                let trimmed = val.trim().to_string();
                                if trimmed.is_empty() {
                                    let recent = cloud_recent_suggestions(auth, "", 6);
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
                                spawn(async move {
                                    tokio::time::sleep(Duration::from_millis(220)).await;
                                    if *seq.peek() != next_seq {
                                        return;
                                    }
                                    let mut items = cloud_recent_suggestions(auth, &trimmed, 3);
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
                            onclick: move |_| {
                                query.set(String::new());
                                let next_seq = *seq.peek() + 1;
                                seq.set(next_seq);
                                highlighted_idx.set(None);
                                let recent = cloud_recent_suggestions(auth, "", 6);
                                let has = !recent.is_empty();
                                suggests.set(recent);
                                show_suggest.set(has);
                                let _ = document::eval(
                                    "document.getElementById('yt-global-search')?.focus();",
                                );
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
                                let mut submit_pick = submit_search.clone();
                                rsx! {
                                    div {
                                        key: "{sidx}-{s.text}",
                                        class: "suggest-item",
                                        style: "{bg_style}",
                                        onmousedown: move |e: MouseEvent| e.prevent_default(),
                                        onpointerdown: move |e: PointerEvent| e.prevent_default(),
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
                                    }
                                }
                            }
                        }
                    }
                }
            }

            button {
                class: "icon-btn mobile-search-trigger",
                r#type: "button",
                title: crate::i18n::tr(&ui_lang, "Search"),
                aria_label: crate::i18n::tr(&ui_lang, "Search"),
                onclick: move |_| {
                    show_notifs.set(false);
                    show_account_menu.set(false);
                    nav.mobile_search_open.set(true);
                    let _ = document::eval(
                        "setTimeout(() => { const el = document.getElementById('yt-global-search'); if (el) el.focus(); }, 30);",
                    );
                },
                IconSearch {}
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

                QueueNavButton {
                    ui_lang: ui_lang.clone(),
                    on_open: move |_| {
                        let next_seq = *seq.peek() + 1;
                        seq.set(next_seq);
                        highlighted_idx.set(None);
                        show_suggest.set(false);
                        show_notifs.set(false);
                        show_account_menu.set(false);
                        let cur = *player.show_queue.peek();
                        player.show_queue.set(!cur);
                    },
                }

                if has_web {
                    NotifNavButton {
                        ui_lang: ui_lang.clone(),
                        on_toggle: {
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
                                            Ok((mut items, cont)) => {
                                                if *notif_req_seq.peek() == nseq {
                                                    let hit_cap = items.len() >= MAX_NOTIF_ITEMS;
                                                    items.truncate(MAX_NOTIF_ITEMS);
                                                    notifs.set(items);
                                                    notifs_cont.set(if hit_cap { None } else { cont });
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
                            style: "display: flex; align-items: center; justify-content: space-between; padding: 0.25rem 0.375rem 0.5rem; border-bottom: 1px solid var(--border); margin-bottom: 0.375rem; gap: 0.5rem;",
                            span { style: "font-weight: 700;", {crate::i18n::tr(&ui_lang, "Notifications")} }
                            div { class: "row-gap", style: "gap: 0.25rem;",
                                if notif_items.iter().any(|n| !n.is_read) {
                                    button {
                                        class: "btn",
                                        r#type: "button",
                                        style: "padding: 0.1875rem 0.5rem; font-size: 0.75rem;",
                                        onclick: {
                                            let yt = ctx.yt.clone();
                                            move |_| {
                                                let prev_unseen = *auth.unseen_notifs.peek();
                                                let nseq = *notif_req_seq.peek();
                                                let expected_gen = yt.auth_generation();
                                                let mut targets: Vec<(usize, String, String)> = Vec::new();
                                                for (idx, entry) in notifs.write().iter_mut().enumerate() {
                                                    if !entry.is_read {
                                                        entry.is_read = true;
                                                        if let Some(p) = entry.record_click_params.clone() {
                                                            targets.push((idx, entry.id.clone(), p));
                                                        }
                                                    }
                                                }
                                                auth.unseen_notifs.set(0);
                                                notifs_error.set(None);
                                                if !targets.is_empty() {
                                                    let yt = yt.clone();
                                                    let mut nav_toast = nav;
                                                    spawn(async move {
                                                        let mut failed: Vec<(usize, String)> = Vec::new();
                                                        let mut succeeded = 0u64;
                                                        let mut last_err: Option<String> = None;
                                                        for (idx, id, params) in targets {
                                                            match yt.mark_notification_read(&params).await {
                                                                Ok(()) => succeeded += 1,
                                                                Err(err) => {
                                                                    failed.push((idx, id));
                                                                    last_err = Some(err.to_string());
                                                                }
                                                            }
                                                        }
                                                        if let Some(err_msg) = last_err
                                                            && yt.auth_generation() == expected_gen
                                                        {
                                                            let failed_count = failed.len() as u64;
                                                            if *notif_req_seq.peek() == nseq {
                                                                let mut list = notifs.write();
                                                                for (idx, id) in failed {
                                                                    if !id.is_empty() {
                                                                        if let Some(entry) = list.iter_mut().find(|n| n.id == id) {
                                                                            entry.is_read = false;
                                                                        }
                                                                    } else if let Some(entry) = list.get_mut(idx) {
                                                                        entry.is_read = false;
                                                                    }
                                                                }
                                                                notifs_error.set(Some(err_msg.clone()));
                                                            }
                                                            auth.unseen_notifs.set(
                                                                prev_unseen
                                                                    .saturating_sub(succeeded)
                                                                    .max(failed_count),
                                                            );
                                                            nav_toast.show_toast(err_msg, true);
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
                            div { class: "card-sub", style: "padding: 0.625rem;", {crate::i18n::tr(&ui_lang, "Loading...")} }
                        } else if let Some(err) = notifs_error() && notif_items.is_empty() {
                            div { class: "status-box status-err", "{err}" }
                        } else if notif_items.is_empty() {
                            div { class: "card-sub", style: "padding: 0.625rem;", {crate::i18n::tr(&ui_lang, "No notifications.")} }
                        } else {
                            if let Some(err) = notifs_error() {
                                div {
                                    class: "status-box status-err",
                                    style: "padding: 0.5rem 0.625rem; margin: 0 0 0.5rem; font-size: 0.75rem;",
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
                                                        });
                                                    }
                                                    Some(NotificationTarget::Url(url)) => {
                                                        if let Some(resolved) = parse_youtube_url(&url) {
                                                            navigate_resolved(&mut nav, resolved);
                                                        } else {
                                                            open_external_url(&url);
                                                        }
                                                    }
                                                    None => {
                                                        if let Some(vid) = fallback_vid.clone() {
                                                            nav.navigate(Route::watch(vid, None));
                                                        }
                                                    }
                                                }
                                            },
                                            if let Some(av) = &item.channel_avatar {
                                                img { class: "avatar-xs", src: "{av}", loading: "lazy", decoding: "async" }
                                            }
                                            div { style: "flex: 1; min-width: 0;",
                                                div { style: "font-size: 0.8125rem; font-weight: 500;", "{item.title}" }
                                                if let Some(ts) = &item.sent_time {
                                                    div { class: "card-sub", "{ts}" }
                                                }
                                            }
                                            if let Some(th) = &item.thumbnail {
                                                img { class: "notif-thumb", src: "{th}", loading: "lazy", decoding: "async" }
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
                                                                let hit_cap = {
                                                                    let mut list = notifs.write();
                                                                    let remaining = MAX_NOTIF_ITEMS.saturating_sub(list.len());
                                                                    if remaining > 0 {
                                                                        list.extend(more.into_iter().take(remaining));
                                                                    }
                                                                    list.len() >= MAX_NOTIF_ITEMS
                                                                };
                                                                notifs_cont.set(if hit_cap { None } else { next_cont });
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
                            img { src: "{av}", alt: "Account", decoding: "async" }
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
                                        style: "display: flex; align-items: center; gap: 0.625rem; padding: 0.375rem 0.375rem 0.625rem; border-bottom: 1px solid var(--border); margin-bottom: 0.5rem;",
                                        if let Some(av) = account.as_ref().and_then(|a| a.avatar.as_ref()).filter(|s| !s.is_empty()) {
                                            img { class: "avatar-sm", src: "{av}", alt: "Account", decoding: "async" }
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
                                                style: "padding: 0.125rem 0.375rem 0.375rem;",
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
                                                            key: "acc-{acc_id}",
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
                                                                    img { class: "avatar-xs", src: "{av}", loading: "lazy", decoding: "async" }
                                                                } else {
                                                                    div {
                                                                        class: "avatar-xs",
                                                                        style: "display: inline-flex; align-items: center; justify-content: center; font-size: 0.6875rem; font-weight: 700;",
                                                                        "{disp_init}"
                                                                    }
                                                                }
                                                                div { style: "min-width: 0; text-align: left;",
                                                                    div { style: "font-size: 0.8125rem; font-weight: 500; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;", "{disp_name}" }
                                                                    if let Some(sub) = &disp_sub {
                                                                        div { class: "card-sub", style: "font-size: 0.6875rem; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;", "{sub}" }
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
                                        style: "padding: 0.125rem 0.375rem 0.375rem;",
                                        {crate::i18n::tr(&ui_lang, "Switch channel")}
                                    }
                                    for ch in channels {
                                        {
                                            let page_id = ch.page_id.clone();
                                            let session_index = ch.session_index;
                                            let ch_key = format!(
                                                "{}-{}-{}",
                                                page_id.as_deref().unwrap_or(""),
                                                session_index,
                                                ch.name
                                            );
                                            let ctx_sw = ctx.clone();
                                            rsx! {
                                                button {
                                                    key: "ch-{ch_key}",
                                                    class: "popover-item",
                                                    r#type: "button",
                                                    disabled: account_busy() || !has_web,
                                                    onclick: move |_| {
                                                        account_busy.set(true);
                                                        account_error.set(None);
                                                        let ctx_sw = ctx_sw.clone();
                                                        let page_id = page_id.clone();
                                                        spawn(async move {
                                                            match ctx_sw.yt.switch_channel(page_id, session_index).await {
                                                                Ok(_) => {
                                                                    let next_nseq = *notif_req_seq.peek() + 1;
                                                                    notif_req_seq.set(next_nseq);
                                                                    notifs.set(Vec::new());
                                                                    notifs_cont.set(None);
                                                                    notifs_error.set(None);
                                                                    notifs_loading.set(false);
                                                                    notifs_loading_more.set(false);
                                                                    ctx_sw.yt.clear_stream_cache();
                                                                    ctx_sw.yt.clear_page_cache();
                                                                    ctx_sw.store.clear_caches();
                                                                    ctx_sw.clear_feed_snapshots();
                                                                    ctx_sw.proxy.clear_remote_entries();
                                                                    auth.unseen_notifs.set(0);
                                                                    auth.clear_cloud_data();
                                                                    auth.refresh_from_client(&ctx_sw.yt, &ctx_sw.store);
                                                                    nav.bump_subs();
                                                                    if ctx_sw.yt.has_web_auth() {
                                                                        let auth_gen = ctx_sw.yt.auth_generation();
                                                                        if let Ok(cnt) = ctx_sw.yt.unseen_notification_count().await
                                                                            && ctx_sw.yt.auth_generation() == auth_gen
                                                                        {
                                                                            auth.unseen_notifs.set(cnt);
                                                                        }
                                                                    }
                                                                    {
                                                                        let yt_pl = ctx_sw.yt.clone();
                                                                        let nav_pl = nav;
                                                                        spawn(async move {
                                                                            crate::playlist_sync::refresh_all_cloud_lists(
                                                                                &yt_pl,
                                                                                auth,
                                                                                nav_pl,
                                                                            )
                                                                            .await;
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
                                                            img { class: "avatar-xs", src: "{av}", loading: "lazy", decoding: "async" }
                                                        }
                                                        div { style: "min-width: 0; text-align: left;",
                                                            div { style: "font-size: 0.8125rem; font-weight: 500; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;", "{ch.name}" }
                                                            if let Some(sub) = ch.subscriber_text.as_deref().or(ch.handle.as_deref()) {
                                                                div { class: "card-sub", style: "font-size: 0.6875rem;", "{sub}" }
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
                                    style: "padding: 0.25rem 0.625rem 0.5rem; color: var(--info);",
                                    "{status}"
                                }
                            }
                            if let Some(err) = account_error() {
                                div {
                                    class: "status-box status-err",
                                    style: "padding: 0.5rem 0.625rem; margin: 0 0 0.5rem; font-size: 0.75rem;",
                                    "{err}"
                                }
                            }

                            button {
                                class: "popover-item",
                                r#type: "button",
                                disabled: account_busy(),
                                onclick: {
                                    let yt = ctx.yt.clone();
                                    let sync_msg = crate::i18n::tr(&ui_lang, "Syncing...").to_string();
                                    move |_| {
                                        account_busy.set(true);
                                        account_error.set(None);
                                        auth.sync_status.set(Some(sync_msg.clone()));
                                        let yt = yt.clone();
                                        let expected_gen = yt.auth_generation();
                                        spawn(async move {
                                            let (subs_res, pl_res, search_res) = futures_util::join!(
                                                crate::playlist_sync::refresh_cloud_subscriptions(&yt, auth),
                                                crate::playlist_sync::refresh_cloud_playlists(&yt, auth),
                                                crate::playlist_sync::refresh_cloud_search_history(&yt, auth),
                                            );
                                            if yt.auth_generation() != expected_gen {
                                                account_busy.set(false);
                                                return;
                                            }
                                            let mut subs_len = 0usize;
                                            let mut pls_len = 0usize;
                                            let mut searches_len = 0usize;
                                            let mut errors = Vec::new();

                                            match subs_res {
                                                Ok(channels) => subs_len = channels.len(),
                                                Err(e) => errors.push(e),
                                            }
                                            match pl_res {
                                                Ok(snap) => {
                                                    pls_len = snap.owned.len() + snap.saved.len();
                                                }
                                                Err(e) => errors.push(e),
                                            }
                                            match search_res {
                                                Ok(queries) => searches_len = queries.len(),
                                                Err(e) => errors.push(e),
                                            }

                                            if errors.len() == 3 {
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
                                                    format!("{subs_len} subs"),
                                                    format!("{pls_len} playlists"),
                                                ];
                                                if searches_len > 0 {
                                                    parts.push(format!("{searches_len} searches"));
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
                                                ctx_out.uploads.on_account_changed(None);
                                                for job in ctx_out.uploads.snapshot() {
                                                    if matches!(
                                                        job.status,
                                                        yt_store::uploads::UploadStatus::Queued
                                                            | yt_store::uploads::UploadStatus::Uploading
                                                    ) {
                                                        ctx_out.uploads.pause(&job.id);
                                                    }
                                                }
                                                let _ = ctx_out.yt.sign_out().await;
                                                ctx_out.yt.clear_stream_cache();
                                                ctx_out.store.clear_caches();
                                                ctx_out.proxy.clear_remote_entries();
                                                auth.active_uploads.set(ctx_out.uploads.active_count());
                                                auth.sync_status.set(None);
                                                auth.clear_cloud_data();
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
    let mut nav = use_context::<NavState>();
    let auth = use_context::<AuthState>();
    let mut show_all_subs = use_signal(|| false);

    let cur = nav.current();
    let _auth_ver = (auth.version)();
    let _subs_ver = (nav.subs_ver)();
    let collapsed = (nav.sidebar_collapsed)();
    let ui_lang = nav.settings.read().ui_language.clone();

    let all_subs = if *auth.signed_in.read() {
        auth.cloud_subscriptions.read().clone()
    } else {
        Vec::new()
    };
    let total_subs = all_subs.len();
    let subs: Vec<_> = if show_all_subs() {
        all_subs
    } else {
        all_subs.into_iter().take(12).collect()
    };

    let wl_active = matches!(&cur, Route::Playlist { playlist_id } if playlist_id == "WL");
    let liked_active = matches!(&cur, Route::Playlist { playlist_id } if playlist_id == "LL");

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
            button {
                class: if wl_active { "nav-item active" } else { "nav-item" },
                title: crate::i18n::tr(&ui_lang, "Watch Later"),
                onclick: move |_| nav.navigate(Route::Playlist {
                    playlist_id: "WL".into(),
                }),
                IconWatchLater {}
                span { {crate::i18n::tr(&ui_lang, "Watch Later")} }
            }
            button {
                class: if liked_active { "nav-item active" } else { "nav-item" },
                title: crate::i18n::tr(&ui_lang, "Liked Videos"),
                onclick: move |_| nav.navigate(Route::Playlist {
                    playlist_id: "LL".into(),
                }),
                IconLiked {}
                span { {crate::i18n::tr(&ui_lang, "Liked Videos")} }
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
                        let cid = sub.id.clone();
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
                                title: "{sub.name}",
                                onclick: move |_| nav.navigate(Route::Channel { channel_id: cid_click.clone() }),
                                if let Some(av) = &sub.avatar {
                                    img { class: "avatar-xs", src: "{av}", loading: "lazy", decoding: "async" }
                                } else {
                                    span {
                                        class: "avatar-xs",
                                        style: "display: inline-flex; align-items: center; justify-content: center; font-size: 0.6875rem; font-weight: 700;",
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
