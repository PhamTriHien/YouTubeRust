pub mod channel;
pub mod downloads;
pub mod home;
pub mod library;
pub mod playlist;
pub mod search;
pub mod settings;
pub mod shorts;
pub mod studio;
pub mod subs_manager;
pub mod subscriptions;
pub mod watch;

use crate::i18n::tr;
use crate::state::{AppContext, AuthState, NavState, PlayerState, Route};
use crate::ui::icons::{
    IconEdit, IconHeart, IconThumbDown, IconThumbUp, IconTrash, IconVerified,
};
use dioxus::prelude::*;
use std::collections::{HashMap, HashSet};
use yt_core::innertube::parse_youtube_url;
use yt_core::json::now_unix;
use yt_core::{Comment, ResolvedUrl, SearchFilter};

#[component]
pub fn RouteView() -> Element {
    let nav = use_context::<NavState>();
    let current = nav.current();

    use_effect(move || {
        let _route = nav.current();
        let _ = document::eval(
            "const el = document.getElementById('yt-main-scroll'); if (el) el.scrollTop = 0;",
        );
    });

    match current {
        Route::Home => rsx! { home::HomePage {} },
        Route::Shorts { video_id } => {
            let route_key = format!("shorts-{video_id:?}");
            rsx! {
                for k in std::iter::once(route_key) {
                    shorts::ShortsPage {
                        key: "{k}",
                        initial_id: video_id.clone(),
                    }
                }
            }
        }
        Route::Search { query, filter } => {
            let route_key = format!("search-{query}");
            rsx! {
                for k in std::iter::once(route_key) {
                    search::SearchPage {
                        key: "{k}",
                        query: query.clone(),
                        initial_filter: filter,
                    }
                }
            }
        }
        Route::Watch {
            video_id,
            playlist_id,
            start_secs,
        } => {
            let route_key = format!("watch-{video_id}-{playlist_id:?}");
            rsx! {
                for k in std::iter::once(route_key) {
                    watch::WatchPage {
                        key: "{k}",
                        video_id: video_id.clone(),
                        playlist_id: playlist_id.clone(),
                        start_secs,
                    }
                }
            }
        }
        Route::Channel { channel_id } => {
            let route_key = format!("chan-{channel_id}");
            rsx! {
                for k in std::iter::once(route_key) {
                    channel::ChannelPage {
                        key: "{k}",
                        channel_id: channel_id.clone(),
                    }
                }
            }
        }
        Route::Playlist {
            playlist_id,
            is_local,
        } => {
            let route_key = format!("pl-{playlist_id}-{is_local}");
            rsx! {
                for k in std::iter::once(route_key) {
                    playlist::PlaylistPage {
                        key: "{k}",
                        playlist_id: playlist_id.clone(),
                        is_local,
                    }
                }
            }
        }
        Route::Subscriptions => rsx! { subscriptions::SubscriptionsPage {} },
        Route::Library { tab } => {
            let route_key = format!("lib-{tab}");
            rsx! {
                for k in std::iter::once(route_key) {
                    library::LibraryPage {
                        key: "{k}",
                        initial_tab: tab.clone(),
                    }
                }
            }
        }
        Route::Downloads => rsx! { downloads::DownloadsPage {} },
        Route::Studio { tab } => {
            let route_key = format!("studio-{tab}");
            rsx! {
                for k in std::iter::once(route_key) {
                    studio::StudioPage {
                        key: "{k}",
                        initial_tab: tab.clone(),
                    }
                }
            }
        }
        Route::Settings => rsx! { settings::SettingsPage {} },
    }
}

pub(super) fn copy_to_clipboard(text: &str) {
    let text_json = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
    let script = format!(
        r#"(() => {{
            const text = {text_json};
            const fallback = () => {{
                try {{
                    const ta = document.createElement('textarea');
                    ta.value = text;
                    ta.setAttribute('readonly', '');
                    ta.style.position = 'fixed';
                    ta.style.opacity = '0';
                    ta.style.left = '-9999px';
                    document.body.appendChild(ta);
                    ta.select();
                    document.execCommand('copy');
                    document.body.removeChild(ta);
                }} catch (_) {{}}
            }};
            if (navigator.clipboard && navigator.clipboard.writeText) {{
                navigator.clipboard.writeText(text).catch(fallback);
            }} else {{
                fallback();
            }}
        }})();"#
    );
    let _ = document::eval(&script);
}

#[derive(Clone, PartialEq)]
enum RichSegment {
    Plain(String),
    Timestamp { label: String, secs: f64 },
    Link(String),
    Hashtag(String),
    Mention(String),
}

fn trim_url_trailing(raw: &str) -> &str {
    let mut end = raw.len();
    loop {
        let slice = &raw[..end];
        let Some(last) = slice.chars().next_back() else {
            break;
        };
        let strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' => true,
            ')' => slice.matches(')').count() > slice.matches('(').count(),
            ']' => slice.matches(']').count() > slice.matches('[').count(),
            '}' => slice.matches('}').count() > slice.matches('{').count(),
            _ => false,
        };
        if strip {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    &raw[..end]
}

fn find_next_url(text: &str) -> Option<(usize, usize)> {
    let mut search_from = 0usize;
    while search_from < text.len() {
        let tail = &text[search_from..];
        let rel_http = tail.find("http://");
        let rel_https = tail.find("https://");
        let rel = match (rel_http, rel_https) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => return None,
        };
        let start = search_from + rel;
        let prev_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        let scheme_len = if text[start..].starts_with("https://") {
            8
        } else {
            7
        };
        if !prev_ok {
            search_from = start + scheme_len;
            continue;
        }
        let after_start = &text[start..];
        let raw_end = after_start
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`'))
            .unwrap_or(after_start.len());
        let cleaned = trim_url_trailing(&after_start[..raw_end]);
        if cleaned.len() > scheme_len {
            return Some((start, start + cleaned.len()));
        }
        search_from = start + scheme_len;
    }
    None
}

fn parse_timestamp_at(text: &str, start: usize) -> Option<(usize, f64)> {
    let prev_ok = text[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_ascii_alphanumeric() && !matches!(c, ':' | '.' | '/'));
    if !prev_ok {
        return None;
    }
    let bytes = text.as_bytes();
    let mut pos = start;
    let d1_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    let d1_len = pos - d1_start;
    if d1_len == 0 || d1_len > 3 || pos >= bytes.len() || bytes[pos] != b':' {
        return None;
    }
    let first_num: u64 = text[d1_start..pos].parse().ok()?;
    pos += 1;

    if pos + 2 > bytes.len() || !bytes[pos].is_ascii_digit() || !bytes[pos + 1].is_ascii_digit() {
        return None;
    }
    let second_num: u64 = text[pos..pos + 2].parse().ok()?;
    pos += 2;
    if second_num >= 60 {
        return None;
    }

    let (end, total_secs) = if pos < bytes.len() && bytes[pos] == b':' {
        let third_start = pos + 1;
        if third_start + 2 > bytes.len()
            || !bytes[third_start].is_ascii_digit()
            || !bytes[third_start + 1].is_ascii_digit()
        {
            return None;
        }
        let third_num: u64 = text[third_start..third_start + 2].parse().ok()?;
        if third_num >= 60 {
            return None;
        }
        let end = third_start + 2;
        (end, first_num * 3600 + second_num * 60 + third_num)
    } else {
        (pos, first_num * 60 + second_num)
    };

    let next_ok = text[end..]
        .chars()
        .next()
        .is_none_or(|c| !c.is_ascii_alphanumeric() && c != ':');
    if !next_ok {
        return None;
    }
    Some((end, total_secs as f64))
}

fn find_next_timestamp(text: &str) -> Option<(usize, usize, f64)> {
    let mut i = 0usize;
    while i < text.len() {
        let rel = text[i..].find(|c: char| c.is_ascii_digit())?;
        let pos = i + rel;
        if let Some((end, secs)) = parse_timestamp_at(text, pos) {
            return Some((pos, end, secs));
        }
        i = pos + 1;
    }
    None
}

fn find_next_hashtag(text: &str) -> Option<(usize, usize)> {
    let mut search_from = 0usize;
    while search_from < text.len() {
        let rel = text[search_from..].find('#')?;
        let start = search_from + rel;
        let prev_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '_' | '&' | '/' | '#'));
        if prev_ok {
            let after = &text[start + 1..];
            let mut end = start + 1;
            let mut has_alpha = false;
            for (idx, ch) in after.char_indices() {
                if ch.is_alphanumeric() || ch == '_' {
                    if ch.is_alphabetic() {
                        has_alpha = true;
                    }
                    end = start + 1 + idx + ch.len_utf8();
                } else {
                    break;
                }
            }
            if end > start + 1 && has_alpha {
                return Some((start, end));
            }
        }
        search_from = start + 1;
    }
    None
}

fn find_next_mention(text: &str) -> Option<(usize, usize)> {
    let mut search_from = 0usize;
    while search_from < text.len() {
        let rel = text[search_from..].find('@')?;
        let start = search_from + rel;
        let prev_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '_' | '.' | '/'));
        if prev_ok {
            let after = &text[start + 1..];
            let mut end = start + 1;
            let mut has_alnum = false;
            for (idx, ch) in after.char_indices() {
                if ch.is_alphanumeric() || matches!(ch, '_' | '.' | '-') {
                    if ch.is_alphanumeric() {
                        has_alnum = true;
                    }
                    end = start + 1 + idx + ch.len_utf8();
                } else {
                    break;
                }
            }
            while end > start + 1 && text[..end].ends_with(['.', '-']) {
                end -= 1;
            }
            if end > start + 2 && has_alnum {
                return Some((start, end));
            }
        }
        search_from = start + 1;
    }
    None
}

fn parse_rich_segments(text: &str) -> Vec<RichSegment> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let next_url = find_next_url(rest);
        let next_ts = find_next_timestamp(rest);
        let next_tag = find_next_hashtag(rest);
        let next_mention = find_next_mention(rest);
        enum Pick {
            Url(usize, usize),
            Ts(usize, usize, f64),
            Tag(usize, usize),
            Mention(usize, usize),
        }
        let mut pick: Option<(usize, Pick)> = None;
        if let Some((us, ue)) = next_url {
            pick = Some((us, Pick::Url(us, ue)));
        }
        if let Some((ts, te, secs)) = next_ts
            && pick.as_ref().is_none_or(|(best_s, _)| ts < *best_s)
        {
            pick = Some((ts, Pick::Ts(ts, te, secs)));
        }
        if let Some((hs, he)) = next_tag
            && pick.as_ref().is_none_or(|(best_s, _)| hs < *best_s)
        {
            pick = Some((hs, Pick::Tag(hs, he)));
        }
        if let Some((ms, me)) = next_mention
            && pick.as_ref().is_none_or(|(best_s, _)| ms < *best_s)
        {
            pick = Some((ms, Pick::Mention(ms, me)));
        }
        let Some((_, chosen)) = pick else {
            out.push(RichSegment::Plain(rest.to_string()));
            break;
        };
        match chosen {
            Pick::Url(s, e) => {
                if s > 0 {
                    out.push(RichSegment::Plain(rest[..s].to_string()));
                }
                out.push(RichSegment::Link(rest[s..e].to_string()));
                rest = &rest[e..];
            }
            Pick::Ts(s, e, secs) => {
                if s > 0 {
                    out.push(RichSegment::Plain(rest[..s].to_string()));
                }
                out.push(RichSegment::Timestamp {
                    label: rest[s..e].to_string(),
                    secs,
                });
                rest = &rest[e..];
            }
            Pick::Tag(s, e) => {
                if s > 0 {
                    out.push(RichSegment::Plain(rest[..s].to_string()));
                }
                out.push(RichSegment::Hashtag(rest[s..e].to_string()));
                rest = &rest[e..];
            }
            Pick::Mention(s, e) => {
                if s > 0 {
                    out.push(RichSegment::Plain(rest[..s].to_string()));
                }
                out.push(RichSegment::Mention(rest[s..e].to_string()));
                rest = &rest[e..];
            }
        }
    }
    out
}

fn is_youtube_host_url(raw: &str) -> bool {
    let rest = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or("");
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority
        .rsplit('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    host == "youtu.be"
        || host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtube-nocookie.com"
        || host.ends_with(".youtube-nocookie.com")
}

fn navigate_resolved_url(nav: &mut NavState, resolved: ResolvedUrl) {
    match resolved {
        ResolvedUrl::Video(video_id) => {
            nav.navigate(Route::watch(video_id, None));
        }
        ResolvedUrl::Short(id) => {
            nav.navigate(Route::Shorts { video_id: Some(id) });
        }
        ResolvedUrl::VideoAt {
            video_id,
            playlist_id,
            start_secs,
        } => {
            nav.navigate(Route::Watch {
                video_id,
                playlist_id,
                start_secs: start_secs.map(|s| s as f64),
            });
        }
        ResolvedUrl::Channel(channel_id) => {
            nav.navigate(Route::Channel { channel_id });
        }
        ResolvedUrl::Playlist(playlist_id) => {
            nav.navigate(Route::Playlist {
                playlist_id,
                is_local: false,
            });
        }
    }
}

pub fn render_rich_text(
    text: &str,
    mut player: PlayerState,
    mut nav: NavState,
    yt: yt_core::YtClient,
) -> Element {
    let segments = parse_rich_segments(text);
    rsx! {
        for (idx, seg) in segments.into_iter().enumerate() {
            match seg {
                RichSegment::Plain(txt) => rsx! {
                    span { key: "rp-{idx}", "{txt}" }
                },
                RichSegment::Timestamp { label, secs } => rsx! {
                    button {
                        key: "rt-{idx}",
                        class: "rich-ts",
                        r#type: "button",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            player.request_seek(secs);
                        },
                        "{label}"
                    }
                },
                RichSegment::Link(url) => rsx! {
                    a {
                        key: "rl-{idx}",
                        class: "rich-link",
                        href: "{url}",
                        onclick: {
                            let yt = yt.clone();
                            move |e: MouseEvent| {
                                e.prevent_default();
                                e.stop_propagation();
                                if let Some(resolved) = parse_youtube_url(&url) {
                                    navigate_resolved_url(&mut nav, resolved);
                                } else if is_youtube_host_url(&url) {
                                    let yt = yt.clone();
                                    let href = url.clone();
                                    let mut nav_async = nav;
                                    spawn(async move {
                                        match yt.resolve_url(&href).await {
                                            Ok(resolved) => navigate_resolved_url(&mut nav_async, resolved),
                                            Err(_) => crate::ui::shell::open_external_url(&href),
                                        }
                                    });
                                } else {
                                    crate::ui::shell::open_external_url(&url);
                                }
                            }
                        },
                        "{url}"
                    }
                },
                RichSegment::Hashtag(tag) => rsx! {
                    button {
                        key: "rh-{idx}",
                        class: "rich-link",
                        r#type: "button",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            nav.navigate(Route::Search {
                                query: tag.clone(),
                                filter: SearchFilter::default(),
                            });
                        },
                        "{tag}"
                    }
                },
                RichSegment::Mention(handle) => rsx! {
                    button {
                        key: "rm-{idx}",
                        class: "rich-link",
                        r#type: "button",
                        onclick: {
                            let yt = yt.clone();
                            move |e: MouseEvent| {
                                e.stop_propagation();
                                let yt = yt.clone();
                                let h = handle.clone();
                                let mut nav_async = nav;
                                spawn(async move {
                                    let url = format!("https://www.youtube.com/{h}");
                                    match yt.resolve_url(&url).await {
                                        Ok(resolved) => navigate_resolved_url(&mut nav_async, resolved),
                                        Err(_) => nav_async.navigate(Route::Search {
                                            query: h,
                                            filter: SearchFilter::default(),
                                        }),
                                    }
                                });
                            }
                        },
                        "{handle}"
                    }
                },
            }
        }
    }
}

#[derive(Clone, PartialEq)]
enum TextPart {
    Plain(String),
    Emoji { code: String, url: String },
}

fn split_comment_emojis(text: &str, emojis: &[(String, String)]) -> Vec<TextPart> {
    if emojis.is_empty() || text.is_empty() {
        return vec![TextPart::Plain(text.to_string())];
    }
    let mut parts = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut best: Option<(usize, &str, &str)> = None;
        for (code, url) in emojis {
            if code.is_empty() || url.is_empty() {
                continue;
            }
            if let Some(pos) = rest.find(code.as_str()) {
                let replace = match best {
                    None => true,
                    Some((best_pos, best_code, _)) => {
                        pos < best_pos || (pos == best_pos && code.len() > best_code.len())
                    }
                };
                if replace {
                    best = Some((pos, code.as_str(), url.as_str()));
                }
            }
        }
        match best {
            Some((pos, code, url)) => {
                if pos > 0 {
                    parts.push(TextPart::Plain(rest[..pos].to_string()));
                }
                parts.push(TextPart::Emoji {
                    code: code.to_string(),
                    url: url.to_string(),
                });
                rest = &rest[pos + code.len()..];
            }
            None => {
                parts.push(TextPart::Plain(rest.to_string()));
                break;
            }
        }
    }
    parts
}

fn adjust_simple_like_text(current: &str, delta: i64) -> String {
    let trimmed = current.trim();
    if trimmed.is_empty() {
        return if delta > 0 {
            "1".into()
        } else {
            String::new()
        };
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        let next = (n + delta).max(0);
        if next == 0 {
            return String::new();
        }
        return next.to_string();
    }
    current.to_string()
}

fn update_comment_text(
    comments: &mut Signal<Vec<Comment>>,
    replies_map: &mut Signal<HashMap<String, Vec<Comment>>>,
    comment_id: &str,
    new_text: &str,
) {
    for c in comments.write().iter_mut() {
        if c.id == comment_id {
            c.text = new_text.to_string();
            return;
        }
    }
    for reps in replies_map.write().values_mut() {
        for c in reps.iter_mut() {
            if c.id == comment_id {
                c.text = new_text.to_string();
                return;
            }
        }
    }
}

fn remove_comment_entry(
    comments: &mut Signal<Vec<Comment>>,
    replies_map: &mut Signal<HashMap<String, Vec<Comment>>>,
    comment_id: &str,
) {
    {
        let mut list = comments.write();
        if let Some(pos) = list.iter().position(|c| c.id == comment_id) {
            list.remove(pos);
            return;
        }
    }
    for reps in replies_map.write().values_mut() {
        if let Some(pos) = reps.iter().position(|c| c.id == comment_id) {
            reps.remove(pos);
            return;
        }
    }
}
fn set_comment_vote(
    comments: &mut Signal<Vec<Comment>>,
    replies_map: &mut Signal<HashMap<String, Vec<Comment>>>,
    comment_id: &str,
    liked: bool,
    disliked: bool,
    likes_override: Option<String>,
) {
    for c in comments.write().iter_mut() {
        if c.id == comment_id {
            c.is_liked = liked;
            c.is_disliked = disliked;
            if let Some(txt) = likes_override {
                c.likes = txt;
            }
            return;
        }
    }
    for reps in replies_map.write().values_mut() {
        for c in reps.iter_mut() {
            if c.id == comment_id {
                c.is_liked = liked;
                c.is_disliked = disliked;
                if let Some(txt) = likes_override {
                    c.likes = txt;
                }
                return;
            }
        }
    }
}

fn render_comment_body(
    text: &str,
    emojis: &[(String, String)],
    player: PlayerState,
    nav: NavState,
    yt: yt_core::YtClient,
) -> Element {
    let parts = split_comment_emojis(text, emojis);
    rsx! {
        div { style: "white-space: pre-wrap; word-break: break-word;",
            for (idx, part) in parts.into_iter().enumerate() {
                match part {
                    TextPart::Plain(txt) => rsx! {
                        span { key: "p-{idx}", {render_rich_text(&txt, player, nav, yt.clone())} }
                    },
                    TextPart::Emoji { code, url } => rsx! {
                        img {
                            key: "e-{idx}",
                            class: "comment-emoji",
                            src: "{url}",
                            alt: "{code}",
                            title: "{code}",
                        }
                    },
                }
            }
        }
    }
}

#[component]
pub(super) fn CommentsSection(
    video_id: String,
    comments_token: Option<String>,
    sort_tokens: (Option<String>, Option<String>),
    comment_count_text: Option<String>,
    create_comment_params: Option<String>,
    #[props(default = false)] is_post: bool,
) -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();
    let player = use_context::<PlayerState>();

    let effective_token = comments_token.clone().or_else(|| sort_tokens.0.clone());

    let mut prop_token = use_signal(|| effective_token.clone());
    let mut prop_sort = use_signal(|| sort_tokens.clone());
    let mut prop_count = use_signal(|| comment_count_text.clone());

    if *prop_token.peek() != effective_token {
        prop_token.set(effective_token.clone());
    }
    if *prop_sort.peek() != sort_tokens {
        prop_sort.set(sort_tokens.clone());
    }
    if *prop_count.peek() != comment_count_text {
        prop_count.set(comment_count_text.clone());
    }

    let mut comments = use_signal(Vec::<Comment>::new);
    let mut comments_cont = use_signal(|| None::<String>);
    let mut comments_count = use_signal(|| comment_count_text.clone());
    let mut sort_pair = use_signal(|| sort_tokens.clone());
    let mut active_sort = use_signal(|| "top");
    let mut comments_loading = use_signal(|| false);
    let mut load_seq = use_signal(|| 0u64);
    let mut loaded_key = use_signal(|| None::<(String, u64)>);
    let mut comments_expanded = use_signal(|| !cfg!(any(target_os = "android", target_os = "ios")) || is_post);
    let mut checked_viewport = use_signal(|| false);
    let mut expanded_comment_ids = use_signal(HashSet::<String>::new);

    let mut replies_map = use_signal(HashMap::<String, Vec<Comment>>::new);
    let mut replies_cont = use_signal(HashMap::<String, String>::new);
    let mut replies_loading = use_signal(HashSet::<String>::new);
    let mut replies_open = use_signal(HashSet::<String>::new);

    let mut comment_draft = use_signal(String::new);
    let mut comment_posting = use_signal(|| false);
    let mut comment_err = use_signal(|| None::<String>);
    let mut fetched_create_params = use_signal(|| None::<String>);

    let mut replying_to = use_signal(|| None::<(String, String)>);
    let mut reply_draft = use_signal(String::new);
    let mut reply_posting = use_signal(|| false);

    let mut editing_comment = use_signal(|| None::<(String, String)>);
    let mut edit_draft = use_signal(String::new);
    let mut edit_saving = use_signal(|| false);
    let mut confirm_delete_id = use_signal(|| None::<String>);
    let mut deleting_id = use_signal(|| None::<String>);

    let mut inf_epoch = use_signal(|| 0u64);
    let mut inf_triggered = use_signal(|| None::<String>);
    let sentinel_id = use_hook(|| {
        let safe: String = video_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        format!("yt-inf-cmts-{safe}")
    });

    {
        let sid_drop = sentinel_id.clone();
        use_drop(move || {
            crate::ui::shell::stop_infinite_observer(&sid_drop);
        });
    }

    use_effect(move || {
        if !is_post && !cfg!(any(target_os = "android", target_os = "ios")) && !*checked_viewport.peek() {
            checked_viewport.set(true);
            spawn(async move {
                let mut eval = document::eval("dioxus.send(window.innerWidth <= 767);");
                if let Ok(true) = eval.recv::<bool>().await {
                    comments_expanded.set(false);
                }
            });
        }
    });

    let ctx_effect = ctx.clone();
    use_effect(move || {
        let tok_opt = prop_token();
        let sort_val = prop_sort();
        let cnt_val = prop_count();
        let auth_ver = *auth.version.read();

        if comments_count.peek().is_none()
            && let Some(cnt) = cnt_val
        {
            comments_count.set(Some(cnt));
        }
        if sort_pair.peek().0.is_none()
            && sort_pair.peek().1.is_none()
            && (sort_val.0.is_some() || sort_val.1.is_some())
        {
            sort_pair.set(sort_val);
        }
        let Some(tok) = tok_opt else {
            return;
        };
        let key = (tok.clone(), auth_ver);
        if loaded_key.peek().as_ref() == Some(&key) {
            return;
        }
        loaded_key.set(Some(key));
        let seq = *load_seq.peek() + 1;
        load_seq.set(seq);
        comments_loading.set(true);
        comment_err.set(None);
        comments_cont.set(None);
        inf_triggered.set(None);
        replies_map.write().clear();
        replies_cont.write().clear();
        replies_loading.write().clear();
        replies_open.write().clear();
        expanded_comment_ids.write().clear();
        replying_to.set(None);
        editing_comment.set(None);
        confirm_delete_id.set(None);

        let yt = ctx_effect.yt.clone();
        spawn(async move {
            match yt.comments(&tok).await {
                Ok(page) => {
                    if *load_seq.peek() == seq {
                        comments.set(page.comments);
                        comments_cont.set(page.continuation);
                        if page.count_text.is_some() {
                            comments_count.set(page.count_text);
                        }
                        if page.sort_top_token.is_some() || page.sort_new_token.is_some() {
                            sort_pair.set((page.sort_top_token, page.sort_new_token));
                        }
                        if page.create_comment_params.is_some() {
                            fetched_create_params.set(page.create_comment_params);
                        }
                        comments_loading.set(false);
                    }
                }
                Err(e) => {
                    if *load_seq.peek() == seq {
                        comment_err.set(Some(e.to_string()));
                        comments_loading.set(false);
                    }
                }
            }
        });
    });

    let run_load_more_comments = {
        let yt = ctx.yt.clone();
        move |tok: String| {
            if *comments_loading.peek() {
                return;
            }
            let seq = *load_seq.peek();
            comments_loading.set(true);
            let yt = yt.clone();
            spawn(async move {
                match yt.comments(&tok).await {
                    Ok(page) => {
                        if *load_seq.peek() == seq {
                            let mut existing = comments.write();
                            let mut seen: HashSet<String> = existing
                                .iter()
                                .filter(|c| !c.id.is_empty())
                                .map(|c| c.id.clone())
                                .collect();
                            for c in page.comments {
                                if c.id.is_empty() || seen.insert(c.id.clone()) {
                                    existing.push(c);
                                }
                            }
                            comments_cont.set(page.continuation);
                            comments_loading.set(false);
                        }
                    }
                    Err(e) => {
                        if *load_seq.peek() == seq {
                            comment_err.set(Some(e.to_string()));
                            comments_loading.set(false);
                        }
                    }
                }
            });
        }
    };

    let sid_eff = sentinel_id.clone();
    let inf_load_more = run_load_more_comments.clone();
    use_effect(move || {
        let enabled = nav.settings.read().infinite_scroll;
        let expanded = comments_expanded();
        let is_loading = comments_loading();
        let cont = comments_cont();
        let next_ep = *inf_epoch.peek() + 1;
        inf_epoch.set(next_ep);

        if !enabled || !expanded || is_loading {
            crate::ui::shell::stop_infinite_observer(&sid_eff);
            return;
        }
        let Some(token) = cont else {
            crate::ui::shell::stop_infinite_observer(&sid_eff);
            return;
        };
        if inf_triggered.peek().as_deref() == Some(token.as_str()) {
            crate::ui::shell::stop_infinite_observer(&sid_eff);
            return;
        }
        let mut eval = crate::ui::shell::observe_infinite_sentinel(&sid_eff);
        let mut trigger_load = inf_load_more.clone();
        spawn(async move {
            if let Ok(true) = eval.recv::<bool>().await {
                if *inf_epoch.peek() != next_ep
                    || *comments_loading.peek()
                    || comments_cont.peek().as_deref() != Some(token.as_str())
                    || inf_triggered.peek().as_deref() == Some(token.as_str())
                {
                    return;
                }
                inf_triggered.set(Some(token.clone()));
                trigger_load(token);
            }
        });
    });

    let fetched_cp = fetched_create_params();
    let resolved_create_params = create_comment_params.clone().or(fetched_cp);
    let can_compose_top = effective_token.is_some() && (!is_post || resolved_create_params.is_some());
    let has_web = *auth.has_web.read();
    let ui_lang = nav.settings.read().ui_language.clone();
    let top_tok = sort_pair.read().0.clone();
    let new_tok = sort_pair.read().1.clone();
    let cur_comments = comments.read().clone();
    let cur_replies = replies_map.read().clone();
    let cur_replies_cont = replies_cont.read().clone();
    let cur_replies_loading = replies_loading.read().clone();
    let cur_open_replies = replies_open.read().clone();
    let cur_expanded_ids = expanded_comment_ids.read().clone();
    let cur_editing = editing_comment();
    let cur_confirm_del = confirm_delete_id();
    let cur_deleting = deleting_id();

    let submit_top_comment = {
        let yt = ctx.yt.clone();
        let vid = video_id.clone();
        let srv_params = resolved_create_params.clone();
        let refresh_tok_opt = if active_sort() == "new" {
            new_tok.clone().or_else(|| effective_token.clone())
        } else {
            new_tok.clone()
        };
        let you_lbl = tr(&ui_lang, "You").to_string();
        let now_lbl = tr(&ui_lang, "Just now").to_string();
        move || {
            let txt = comment_draft.peek().trim().to_string();
            if txt.is_empty() || *comment_posting.peek() {
                return;
            }
            if !*auth.has_web.peek() {
                auth.show_auth_modal.set(true);
                return;
            }
            comment_posting.set(true);
            comment_err.set(None);
            let yt = yt.clone();
            let vid = vid.clone();
            let srv_params = srv_params.clone();
            let refresh_tok = refresh_tok_opt.clone();
            let acc = auth.account.peek().clone();
            let seq = *load_seq.peek();
            let you_lbl = you_lbl.clone();
            let now_lbl = now_lbl.clone();
            spawn(async move {
                match yt.create_comment(&vid, &txt, srv_params.as_deref()).await {
                    Ok(new_id) => {
                        let author = acc
                            .as_ref()
                            .map(|a| a.name.clone())
                            .filter(|n| !n.is_empty())
                            .unwrap_or(you_lbl);
                        let avatar = acc.and_then(|a| a.avatar);
                        let created_id = new_id
                            .clone()
                            .unwrap_or_else(|| format!("local-{}", now_unix()));
                        let created = Comment {
                            id: created_id.clone(),
                            author,
                            author_avatar: avatar,
                            text: txt,
                            published: now_lbl,
                            is_owner: true,
                            ..Default::default()
                        };
                        comments.write().insert(0, created.clone());
                        comment_draft.set(String::new());
                        if new_id.is_some()
                            && let Some(rtok) = refresh_tok
                            && let Ok(page) = yt.comments(&rtok).await
                            && *load_seq.peek() == seq
                        {
                            let mut next = page.comments;
                            if !next.iter().any(|c| c.id == created_id) {
                                next.insert(0, created);
                            }
                            comments.set(next);
                            comments_cont.set(page.continuation);
                        }
                    }
                    Err(e) => {
                        comment_err.set(Some(e.to_string()));
                    }
                }
                comment_posting.set(false);
            });
        }
    };

    let submit_reply_comment = {
        let yt = ctx.yt.clone();
        let you_lbl = tr(&ui_lang, "You").to_string();
        let now_lbl = tr(&ui_lang, "Just now").to_string();
        move |parent_cid: String, rp: String, parent_rtok: Option<String>| {
            let txt = reply_draft.peek().trim().to_string();
            if txt.is_empty() || *reply_posting.peek() {
                return;
            }
            if !*auth.has_web.peek() {
                auth.show_auth_modal.set(true);
                return;
            }
            reply_posting.set(true);
            comment_err.set(None);
            let yt = yt.clone();
            let acc = auth.account.peek().clone();
            let seq = *load_seq.peek();
            let you_lbl = you_lbl.clone();
            let now_lbl = now_lbl.clone();
            spawn(async move {
                match yt.reply_comment(&rp, &txt).await {
                    Ok(new_id) => {
                        let author = acc
                            .as_ref()
                            .map(|a| a.name.clone())
                            .filter(|n| !n.is_empty())
                            .unwrap_or(you_lbl);
                        let avatar = acc.and_then(|a| a.avatar);
                        let rep_id = new_id
                            .clone()
                            .unwrap_or_else(|| format!("reply-{}", now_unix()));
                        let rep = Comment {
                            id: rep_id.clone(),
                            author,
                            author_avatar: avatar,
                            text: txt,
                            published: now_lbl,
                            is_owner: true,
                            ..Default::default()
                        };
                        replies_map
                            .write()
                            .entry(parent_cid.clone())
                            .or_default()
                            .push(rep.clone());
                        replies_open.write().insert(parent_cid.clone());
                        reply_draft.set(String::new());
                        replying_to.set(None);
                        if new_id.is_some()
                            && let Some(rtok) = parent_rtok
                            && let Ok(rep_page) = yt.comments(&rtok).await
                            && *load_seq.peek() == seq
                        {
                            let mut next = rep_page.comments;
                            if !next.iter().any(|r| r.id == rep_id) {
                                next.push(rep);
                            }
                            replies_map.write().insert(parent_cid.clone(), next);
                            if let Some(nc) = rep_page.continuation {
                                replies_cont.write().insert(parent_cid, nc);
                            } else {
                                replies_cont.write().remove(&parent_cid);
                            }
                        }
                    }
                    Err(e) => {
                        comment_err.set(Some(e.to_string()));
                    }
                }
                reply_posting.set(false);
            });
        }
    };

    rsx! {
        div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 10px;",
            div {
                style: if !is_post { "font-weight: 700; cursor: pointer;" } else { "font-weight: 700;" },
                onclick: move |_| {
                    if !is_post {
                        let next = !*comments_expanded.peek();
                        comments_expanded.set(next);
                    }
                },
                {tr(&ui_lang, "Comments")}
                if let Some(cnt) = comments_count() {
                    " ({cnt})"
                }
            }
            div { class: "row-gap",
                if comments_expanded() {
                    if let Some(tok) = top_tok {
                        button {
                            class: if active_sort() == "top" { "btn btn-active" } else { "btn" },
                            onclick: {
                                let yt = ctx.yt.clone();
                                move |_| {
                                    active_sort.set("top");
                                    let seq = *load_seq.peek() + 1;
                                    load_seq.set(seq);
                                    comments_loading.set(true);
                                    comment_err.set(None);
                                    comments_cont.set(None);
                                    replies_map.write().clear();
                                    replies_cont.write().clear();
                                    replies_loading.write().clear();
                                    replies_open.write().clear();
                                    expanded_comment_ids.write().clear();
                                    replying_to.set(None);
                                    let tok = tok.clone();
                                    let yt = yt.clone();
                                    spawn(async move {
                                        match yt.comments(&tok).await {
                                            Ok(p) => {
                                                if *load_seq.peek() == seq {
                                                    comments.set(p.comments);
                                                    comments_cont.set(p.continuation);
                                                    if p.sort_top_token.is_some() || p.sort_new_token.is_some() {
                                                        sort_pair.set((p.sort_top_token, p.sort_new_token));
                                                    }
                                                    if p.create_comment_params.is_some() {
                                                        fetched_create_params.set(p.create_comment_params);
                                                    }
                                                    comments_loading.set(false);
                                                }
                                            }
                                            Err(e) => {
                                                if *load_seq.peek() == seq {
                                                    comment_err.set(Some(e.to_string()));
                                                    comments_loading.set(false);
                                                }
                                            }
                                        }
                                    });
                                }
                            },
                            {tr(&ui_lang, "Top")}
                        }
                    }
                    if let Some(tok) = new_tok {
                        button {
                            class: if active_sort() == "new" { "btn btn-active" } else { "btn" },
                            onclick: {
                                let yt = ctx.yt.clone();
                                move |_| {
                                    active_sort.set("new");
                                    let seq = *load_seq.peek() + 1;
                                    load_seq.set(seq);
                                    comments_loading.set(true);
                                    comment_err.set(None);
                                    comments_cont.set(None);
                                    replies_map.write().clear();
                                    replies_cont.write().clear();
                                    replies_loading.write().clear();
                                    replies_open.write().clear();
                                    expanded_comment_ids.write().clear();
                                    replying_to.set(None);
                                    let tok = tok.clone();
                                    let yt = yt.clone();
                                    spawn(async move {
                                        match yt.comments(&tok).await {
                                            Ok(p) => {
                                                if *load_seq.peek() == seq {
                                                    comments.set(p.comments);
                                                    comments_cont.set(p.continuation);
                                                    if p.sort_top_token.is_some() || p.sort_new_token.is_some() {
                                                        sort_pair.set((p.sort_top_token, p.sort_new_token));
                                                    }
                                                    if p.create_comment_params.is_some() {
                                                        fetched_create_params.set(p.create_comment_params);
                                                    }
                                                    comments_loading.set(false);
                                                }
                                            }
                                            Err(e) => {
                                                if *load_seq.peek() == seq {
                                                    comment_err.set(Some(e.to_string()));
                                                    comments_loading.set(false);
                                                }
                                            }
                                        }
                                    });
                                }
                            },
                            {tr(&ui_lang, "Newest")}
                        }
                    }
                    if !is_post {
                        button {
                            class: "btn",
                            r#type: "button",
                            onclick: move |_| comments_expanded.set(false),
                            {tr(&ui_lang, "Collapse")}
                        }
                    }
                } else {
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: move |_| comments_expanded.set(true),
                        {tr(&ui_lang, "Show all")}
                    }
                }
            }
        }

        if !comments_expanded() {
            div {
                class: "comment-preview-card",
                onclick: move |_| comments_expanded.set(true),
                if let Some(first) = cur_comments.first() {
                    if let Some(av) = &first.author_avatar {
                        img {
                            class: "avatar-sm",
                            src: "{av}",
                            loading: "lazy",
                        }
                    }
                    div { style: "flex: 1; min-width: 0;",
                        div { class: "card-sub", style: "margin-bottom: 2px; align-items: center;",
                            span { style: "font-weight: 600; color: var(--text);", "{first.author}" }
                            if !first.published.is_empty() {
                                span { "· {first.published}" }
                            }
                        }
                        div { class: "comment-preview-text", "{first.text}" }
                    }
                } else if let Some(err) = comment_err() {
                    div { class: "status-box status-err", style: "padding: 8px 10px; width: 100%;", "{err}" }
                } else if effective_token.is_none() && !comments_loading() {
                    div { class: "card-sub", {tr(&ui_lang, "Comments are turned off.")} }
                } else if comments_loading() {
                    div { class: "card-sub", {tr(&ui_lang, "Loading...")} }
                } else {
                    div { class: "card-sub", {tr(&ui_lang, "No comments.")} }
                }
            }
        } else {
        if can_compose_top {
            div { class: "comment-composer",
                textarea {
                    class: "comment-textarea",
                    placeholder: if has_web { tr(&ui_lang, "Add a comment...") } else { tr(&ui_lang, "Sign in to comment") },
                    value: "{comment_draft()}",
                    oninput: move |e| comment_draft.set(e.value()),
                    onkeydown: {
                        let mut submit_top = submit_top_comment.clone();
                        move |e: KeyboardEvent| {
                            if e.key() == Key::Enter && e.modifiers().ctrl() {
                                e.prevent_default();
                                submit_top();
                            }
                        }
                    },
                }
                div { class: "row-gap", style: "justify-content: flex-end;",
                    if has_web {
                        button {
                            class: "btn btn-primary",
                            disabled: comment_posting() || comment_draft().trim().is_empty(),
                            onclick: {
                                let mut submit_top = submit_top_comment.clone();
                                move |_| submit_top()
                            },
                            {if comment_posting() { tr(&ui_lang, "Loading...") } else { tr(&ui_lang, "Comment") }}
                        }
                    } else {
                        button {
                            class: "btn btn-primary",
                            onclick: move |_| auth.show_auth_modal.set(true),
                            {tr(&ui_lang, "Sign in to comment")}
                        }
                    }
                }
            }
        }

        if let Some(err) = comment_err() {
            div { class: "status-box status-err", style: "padding: 10px 12px;", "{err}" }
        }

        if effective_token.is_none() && cur_comments.is_empty() && !comments_loading() {
            div { class: "card-sub", {tr(&ui_lang, "Comments are turned off.")} }
        } else if comments_loading() && cur_comments.is_empty() {
            div { class: "card-sub", {tr(&ui_lang, "Loading...")} }
        } else if cur_comments.is_empty() {
            div { class: "card-sub", {tr(&ui_lang, "No comments.")} }
        } else {
            for c in cur_comments.into_iter() {
                {
                    let cid = c.id.clone();
                    let reps = cur_replies.get(&cid).cloned();
                    let rep_cont_tok = cur_replies_cont.get(&cid).cloned();
                    let is_rep_loading = cur_replies_loading.contains(&cid);
                    let is_replies_open = cur_open_replies.contains(&cid);
                    let active_reply_target = replying_to();
                    let is_replying = active_reply_target
                        .as_ref()
                        .is_some_and(|(pid, _)| pid == &cid);
                    let author_cid = c.author_id.clone();

                    rsx! {
                        div { class: "comment-item", key: "{cid}",
                            if let Some(av) = &c.author_avatar {
                                img {
                                    class: "avatar-sm",
                                    src: "{av}",
                                    loading: "lazy",
                                    style: if author_cid.is_some() { "cursor: pointer;" } else { "" },
                                    onclick: {
                                        let ch = author_cid.clone();
                                        move |_| {
                                            if let Some(id) = &ch {
                                                nav.navigate(Route::Channel { channel_id: id.clone() });
                                            }
                                        }
                                    }
                                }
                            }
                            div { style: "flex: 1; min-width: 0;",
                                div { class: "card-sub", style: "margin-bottom: 4px; align-items: center;",
                                    span {
                                        style: if author_cid.is_some() {
                                            "font-weight: 600; color: var(--text); cursor: pointer;"
                                        } else {
                                            "font-weight: 600; color: var(--text);"
                                        },
                                        onclick: {
                                            let ch = author_cid.clone();
                                            move |_| {
                                                if let Some(id) = &ch {
                                                    nav.navigate(Route::Channel { channel_id: id.clone() });
                                                }
                                            }
                                        },
                                        "{c.author}"
                                    }
                                    if c.is_creator {
                                        span {
                                            style: "background: var(--btn-bg); padding: 1px 6px; border-radius: 999px; font-size: 11px; color: var(--text);",
                                            {tr(&ui_lang, "Creator")}
                                        }
                                    }
                                    if c.is_verified {
                                        span {
                                            title: tr(&ui_lang, "Verified"),
                                            style: "display: inline-flex; align-items: center;",
                                            IconVerified { size: 13 }
                                        }
                                    }
                                    if c.is_pinned {
                                        span { {format!("· {}", tr(&ui_lang, "Pinned"))} }
                                    }
                                    if !c.published.is_empty() {
                                        span { "· {c.published}" }
                                    }
                                }

                                if cur_editing.as_ref().is_some_and(|(eid, _)| eid == &cid) {
                                    div { class: "comment-composer", style: "margin-top: 6px; margin-bottom: 6px;",
                                        textarea {
                                            class: "comment-textarea",
                                            value: "{edit_draft()}",
                                            oninput: move |e| edit_draft.set(e.value()),
                                        }
                                        div { class: "row-gap", style: "justify-content: flex-end; gap: 6px;",
                                            button {
                                                class: "btn btn-primary",
                                                r#type: "button",
                                                disabled: edit_saving() || edit_draft().trim().is_empty(),
                                                onclick: {
                                                    let yt = ctx.yt.clone();
                                                    let eid = cid.clone();
                                                    let ep = cur_editing.as_ref().map(|(_, p)| p.clone()).unwrap_or_default();
                                                    move |_| {
                                                        let new_txt = edit_draft.peek().trim().to_string();
                                                        if new_txt.is_empty() || *edit_saving.peek() {
                                                            return;
                                                        }
                                                        edit_saving.set(true);
                                                        comment_err.set(None);
                                                        let yt = yt.clone();
                                                        let eid = eid.clone();
                                                        let ep = ep.clone();
                                                        spawn(async move {
                                                            match yt.update_comment(&ep, &new_txt).await {
                                                                Ok(()) => {
                                                                    update_comment_text(&mut comments, &mut replies_map, &eid, &new_txt);
                                                                    editing_comment.set(None);
                                                                }
                                                                Err(e) => comment_err.set(Some(e.to_string())),
                                                            }
                                                            edit_saving.set(false);
                                                        });
                                                    }
                                                },
                                                {if edit_saving() { tr(&ui_lang, "Loading...") } else { tr(&ui_lang, "Save") }}
                                            }
                                            button {
                                                class: "btn",
                                                r#type: "button",
                                                disabled: edit_saving(),
                                                onclick: move |_| editing_comment.set(None),
                                                {tr(&ui_lang, "Cancel")}
                                            }
                                        }
                                    }
                                } else {
                                    {
                                        let needs_clamp = c.text.lines().count() > 4 || c.text.chars().count() > 240;
                                        let is_c_expanded = cur_expanded_ids.contains(&cid);
                                        rsx! {
                                            if needs_clamp {
                                                div { class: if is_c_expanded { "" } else { "comment-body-clamped" },
                                                    {render_comment_body(&c.text, &c.emojis, player, nav, ctx.yt.clone())}
                                                }
                                                button {
                                                    class: "comment-expand-btn",
                                                    r#type: "button",
                                                    onclick: {
                                                        let cid_tog = cid.clone();
                                                        move |_| {
                                                            let mut set = expanded_comment_ids.write();
                                                            if !set.remove(&cid_tog) {
                                                                set.insert(cid_tog.clone());
                                                            }
                                                        }
                                                    },
                                                    {tr(&ui_lang, if is_c_expanded { "Show less" } else { "Read more" })}
                                                }
                                            } else {
                                                {render_comment_body(&c.text, &c.emojis, player, nav, ctx.yt.clone())}
                                            }
                                        }
                                    }
                                }

                                if let Some((img_url, _)) = &c.image {
                                    img {
                                        class: "comment-inline-img",
                                        src: "{img_url}",
                                        loading: "lazy",
                                    }
                                }

                                div { class: "card-sub", style: "margin-top: 6px; align-items: center; gap: 6px;",
                                    button {
                                        class: if c.is_liked { "btn btn-active" } else { "btn" },
                                        style: "padding: 3px 10px; font-size: 12px;",
                                        onclick: {
                                            let yt = ctx.yt.clone();
                                            let cid_vote = cid.clone();
                                            let prev_liked = c.is_liked;
                                            let prev_disliked = c.is_disliked;
                                            let prev_likes_text = c.likes.clone();
                                            let like_tok = c.like_token.clone();
                                            let unlike_tok = c.unlike_token.clone();
                                            let ui_lang_vote = ui_lang.clone();
                                            move |_| {
                                                if !*auth.has_web.peek() {
                                                    auth.show_auth_modal.set(true);
                                                    return;
                                                }
                                                let tok = if prev_liked {
                                                    unlike_tok.clone()
                                                } else {
                                                    like_tok.clone()
                                                };
                                                let Some(tok) = tok else {
                                                    comment_err.set(Some(tr(&ui_lang_vote, "Like action is unavailable for this comment.").into()));
                                                    return;
                                                };
                                                comment_err.set(None);
                                                let next_liked = !prev_liked;
                                                let next_disliked = if next_liked { false } else { prev_disliked };
                                                let delta = if next_liked { 1 } else { -1 };
                                                let next_likes = adjust_simple_like_text(&prev_likes_text, delta);
                                                set_comment_vote(
                                                    &mut comments,
                                                    &mut replies_map,
                                                    &cid_vote,
                                                    next_liked,
                                                    next_disliked,
                                                    Some(next_likes),
                                                );
                                                let yt = yt.clone();
                                                let cid_err = cid_vote.clone();
                                                let rollback_likes = prev_likes_text.clone();
                                                spawn(async move {
                                                    if let Err(e) = yt.comment_action(&tok).await {
                                                        set_comment_vote(
                                                            &mut comments,
                                                            &mut replies_map,
                                                            &cid_err,
                                                            prev_liked,
                                                            prev_disliked,
                                                            Some(rollback_likes),
                                                        );
                                                        comment_err.set(Some(e.to_string()));
                                                    }
                                                });
                                            }
                                        },
                                        IconThumbUp { size: 13 }
                                        if !c.likes.is_empty() {
                                            " {c.likes}"
                                        }
                                    }
                                    button {
                                        class: if c.is_disliked { "btn btn-active" } else { "btn" },
                                        style: "padding: 3px 10px; font-size: 12px;",
                                        onclick: {
                                            let yt = ctx.yt.clone();
                                            let cid_vote = cid.clone();
                                            let prev_liked = c.is_liked;
                                            let prev_disliked = c.is_disliked;
                                            let prev_likes_text = c.likes.clone();
                                            let dis_tok = c.dislike_token.clone();
                                            let undis_tok = c.undislike_token.clone();
                                            let ui_lang_vote = ui_lang.clone();
                                            move |_| {
                                                if !*auth.has_web.peek() {
                                                    auth.show_auth_modal.set(true);
                                                    return;
                                                }
                                                let tok = if prev_disliked {
                                                    undis_tok.clone()
                                                } else {
                                                    dis_tok.clone()
                                                };
                                                let Some(tok) = tok else {
                                                    comment_err.set(Some(tr(&ui_lang_vote, "Dislike action is unavailable for this comment.").into()));
                                                    return;
                                                };
                                                comment_err.set(None);
                                                let next_disliked = !prev_disliked;
                                                let next_liked = if next_disliked { false } else { prev_liked };
                                                let next_likes = if next_disliked && prev_liked {
                                                    Some(adjust_simple_like_text(&prev_likes_text, -1))
                                                } else {
                                                    None
                                                };
                                                set_comment_vote(
                                                    &mut comments,
                                                    &mut replies_map,
                                                    &cid_vote,
                                                    next_liked,
                                                    next_disliked,
                                                    next_likes,
                                                );
                                                let yt = yt.clone();
                                                let cid_err = cid_vote.clone();
                                                let rollback_likes = prev_likes_text.clone();
                                                spawn(async move {
                                                    if let Err(e) = yt.comment_action(&tok).await {
                                                        set_comment_vote(
                                                            &mut comments,
                                                            &mut replies_map,
                                                            &cid_err,
                                                            prev_liked,
                                                            prev_disliked,
                                                            Some(rollback_likes),
                                                        );
                                                        comment_err.set(Some(e.to_string()));
                                                    }
                                                });
                                            }
                                        },
                                        IconThumbDown { size: 13 }
                                    }
                                    if c.hearted {
                                        span {
                                            title: tr(&ui_lang, "Hearted by creator"),
                                            style: "display: inline-flex; align-items: center; color: var(--accent);",
                                            IconHeart { size: 14 }
                                        }
                                    }
                                    if let Some(rp) = c.reply_params.clone() {
                                        button {
                                            class: "btn",
                                            style: "padding: 3px 10px; font-size: 12px;",
                                            onclick: {
                                                let cid_rep = cid.clone();
                                                move |_| {
                                                    if !*auth.has_web.peek() {
                                                        auth.show_auth_modal.set(true);
                                                        return;
                                                    }
                                                    let same_parent = replying_to
                                                        .peek()
                                                        .as_ref()
                                                        .is_some_and(|(pid, _)| pid == &cid_rep);
                                                    if same_parent {
                                                        replying_to.set(None);
                                                    } else {
                                                        reply_draft.set(String::new());
                                                        replying_to.set(Some((cid_rep.clone(), rp.clone())));
                                                    }
                                                }
                                            },
                                            {tr(&ui_lang, "Reply")}
                                        }
                                    }
                                    if let Some(rtok) = c.replies_token.clone() {
                                        button {
                                            class: "btn",
                                            style: "padding: 3px 10px; font-size: 12px;",
                                            onclick: {
                                                let yt = ctx.yt.clone();
                                                let cid_rep = cid.clone();
                                                move |_| {
                                                    if replies_open.peek().contains(&cid_rep) {
                                                        replies_open.write().remove(&cid_rep);
                                                        return;
                                                    }
                                                    replies_open.write().insert(cid_rep.clone());
                                                    if replies_map.peek().contains_key(&cid_rep)
                                                        || replies_loading.peek().contains(&cid_rep)
                                                    {
                                                        return;
                                                    }
                                                    replies_loading.write().insert(cid_rep.clone());
                                                    let seq = *load_seq.peek();
                                                    let tok = rtok.clone();
                                                    let cid_fetch = cid_rep.clone();
                                                    let yt = yt.clone();
                                                    spawn(async move {
                                                        match yt.comments(&tok).await {
                                                            Ok(rep) => {
                                                                if *load_seq.peek() == seq {
                                                                    replies_map.write().insert(cid_fetch.clone(), rep.comments);
                                                                    if let Some(next_c) = rep.continuation {
                                                                        replies_cont.write().insert(cid_fetch.clone(), next_c);
                                                                    } else {
                                                                        replies_cont.write().remove(&cid_fetch);
                                                                    }
                                                                }
                                                            }
                                                            Err(e) => {
                                                                if *load_seq.peek() == seq {
                                                                    comment_err.set(Some(e.to_string()));
                                                                }
                                                            }
                                                        }
                                                        if *load_seq.peek() == seq {
                                                            replies_loading.write().remove(&cid_fetch);
                                                        }
                                                    });
                                                }
                                            },
                                            if c.reply_count.is_empty() {
                                                if is_replies_open { {tr(&ui_lang, "Hide replies")} } else { {tr(&ui_lang, "Replies")} }
                                            } else if is_replies_open {
                                                {format!("{} ({})", tr(&ui_lang, "Hide replies"), c.reply_count)}
                                            } else {
                                                {format!("{} ({})", tr(&ui_lang, "Replies"), c.reply_count)}
                                            }
                                        }
                                    } else if reps.as_ref().is_some_and(|v| !v.is_empty()) {
                                        button {
                                            class: "btn",
                                            style: "padding: 3px 10px; font-size: 12px;",
                                            onclick: {
                                                let cid_rep = cid.clone();
                                                move |_| {
                                                    if replies_open.peek().contains(&cid_rep) {
                                                        replies_open.write().remove(&cid_rep);
                                                    } else {
                                                        replies_open.write().insert(cid_rep.clone());
                                                    }
                                                }
                                            },
                                            if is_replies_open { {tr(&ui_lang, "Hide replies")} } else { {tr(&ui_lang, "Replies")} }
                                        }
                                    }
                                    if (c.is_owner || c.edit_params.is_some())
                                        && let Some(ep) = c.edit_params.clone()
                                    {
                                        button {
                                            class: "btn",
                                            style: "padding: 3px 10px; font-size: 12px;",
                                            onclick: {
                                                let cid_ed = cid.clone();
                                                let orig_txt = c.text.clone();
                                                move |_| {
                                                    confirm_delete_id.set(None);
                                                    edit_draft.set(orig_txt.clone());
                                                    editing_comment.set(Some((cid_ed.clone(), ep.clone())));
                                                }
                                            },
                                            IconEdit { size: 12 }
                                            span { {tr(&ui_lang, "Edit")} }
                                        }
                                    }
                                    if (c.is_owner || c.delete_token.is_some())
                                        && let Some(dtok) = c.delete_token.clone()
                                    {
                                        if cur_confirm_del.as_deref() == Some(cid.as_str()) {
                                            div { class: "confirm-inline", style: "padding: 2px 8px;",
                                                button {
                                                    class: "btn btn-accent",
                                                    style: "padding: 2px 8px; font-size: 11px;",
                                                    disabled: cur_deleting.as_deref() == Some(cid.as_str()),
                                                    onclick: {
                                                        let yt = ctx.yt.clone();
                                                        let cid_del = cid.clone();
                                                        move |_| {
                                                            deleting_id.set(Some(cid_del.clone()));
                                                            comment_err.set(None);
                                                            let yt = yt.clone();
                                                            let cid_del = cid_del.clone();
                                                            let dtok = dtok.clone();
                                                            spawn(async move {
                                                                match yt.delete_comment(&dtok).await {
                                                                    Ok(()) => {
                                                                        remove_comment_entry(&mut comments, &mut replies_map, &cid_del);
                                                                        confirm_delete_id.set(None);
                                                                    }
                                                                    Err(e) => comment_err.set(Some(e.to_string())),
                                                                }
                                                                deleting_id.set(None);
                                                            });
                                                        }
                                                    },
                                                    {if cur_deleting.as_deref() == Some(cid.as_str()) { tr(&ui_lang, "Deleting...") } else { tr(&ui_lang, "Confirm") }}
                                                }
                                                button {
                                                    class: "btn",
                                                    style: "padding: 2px 8px; font-size: 11px;",
                                                    onclick: move |_| confirm_delete_id.set(None),
                                                    {tr(&ui_lang, "Cancel")}
                                                }
                                            }
                                        } else {
                                            button {
                                                class: "btn",
                                                style: "padding: 3px 10px; font-size: 12px;",
                                                onclick: {
                                                    let cid_del = cid.clone();
                                                    move |_| {
                                                        editing_comment.set(None);
                                                        confirm_delete_id.set(Some(cid_del.clone()));
                                                    }
                                                },
                                                IconTrash { size: 12 }
                                                span { {tr(&ui_lang, "Delete")} }
                                            }
                                        }
                                    }
                                }

                                if is_replying && let Some((_, rparams)) = active_reply_target {
                                    div { class: "row-gap", style: "margin-top: 8px;",
                                        input {
                                            class: "text-input",
                                            style: "flex: 1; min-width: 140px;",
                                            placeholder: tr(&ui_lang, "Write a reply... (Ctrl+Enter to submit)"),
                                            value: "{reply_draft()}",
                                            oninput: move |e| reply_draft.set(e.value()),
                                            onkeydown: {
                                                let mut submit_rep = submit_reply_comment.clone();
                                                let cid_target = cid.clone();
                                                let rp = rparams.clone();
                                                let rtok_parent = c.replies_token.clone();
                                                move |e: KeyboardEvent| {
                                                    if e.key() == Key::Enter && e.modifiers().ctrl() {
                                                        e.prevent_default();
                                                        submit_rep(cid_target.clone(), rp.clone(), rtok_parent.clone());
                                                    }
                                                }
                                            },
                                        }
                                        button {
                                            class: "btn btn-primary",
                                            disabled: reply_posting() || reply_draft().trim().is_empty(),
                                            onclick: {
                                                let mut submit_rep = submit_reply_comment.clone();
                                                let cid_target = cid.clone();
                                                let rp = rparams.clone();
                                                let rtok_parent = c.replies_token.clone();
                                                move |_| submit_rep(cid_target.clone(), rp.clone(), rtok_parent.clone())
                                            },
                                            {if reply_posting() { tr(&ui_lang, "Loading...") } else { tr(&ui_lang, "Reply") }}
                                        }
                                        button {
                                            class: "btn",
                                            onclick: move |_| replying_to.set(None),
                                            {tr(&ui_lang, "Cancel")}
                                        }
                                    }
                                }

                                if is_replies_open {
                                    div { style: "margin-top: 8px; padding-left: 12px; border-left: 2px solid var(--border);",
                                        if is_rep_loading && reps.as_ref().is_none_or(|v| v.is_empty()) {
                                            div { class: "card-sub", {tr(&ui_lang, "Loading...")} }
                                        }
                                        if let Some(reps_list) = reps {
                                            for rep in reps_list.into_iter() {
                                                {
                                                    let rep_id = rep.id.clone();
                                                    let rep_author_cid = rep.author_id.clone();
                                                    let rep_author_name = rep.author.clone();
                                                    let rep_reply_params = rep
                                                        .reply_params
                                                        .clone()
                                                        .or_else(|| c.reply_params.clone());
                                                    rsx! {
                                                        div { style: "display: flex; gap: 8px; padding: 6px 0;", key: "{rep_id}",
                                                            if let Some(av) = &rep.author_avatar {
                                                                img {
                                                                    class: "avatar-xs",
                                                                    src: "{av}",
                                                                    loading: "lazy",
                                                                    style: if rep_author_cid.is_some() { "cursor: pointer; flex-shrink: 0;" } else { "flex-shrink: 0;" },
                                                                    onclick: {
                                                                        let ch = rep_author_cid.clone();
                                                                        move |_| {
                                                                            if let Some(id) = &ch {
                                                                                nav.navigate(Route::Channel { channel_id: id.clone() });
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                            div { style: "flex: 1; min-width: 0;",
                                                                div { class: "card-sub", style: "margin-bottom: 2px; align-items: center;",
                                                                    span {
                                                                        style: if rep_author_cid.is_some() {
                                                                            "font-weight: 600; color: var(--text); cursor: pointer;"
                                                                        } else {
                                                                            "font-weight: 600; color: var(--text);"
                                                                        },
                                                                        onclick: {
                                                                            let ch = rep_author_cid.clone();
                                                                            move |_| {
                                                                                if let Some(id) = &ch {
                                                                                    nav.navigate(Route::Channel { channel_id: id.clone() });
                                                                                }
                                                                            }
                                                                        },
                                                                        "{rep.author}"
                                                                    }
                                                                    if rep.is_creator {
                                                                        span {
                                                                            style: "background: var(--btn-bg); padding: 1px 6px; border-radius: 999px; font-size: 11px; color: var(--text);",
                                                                            {tr(&ui_lang, "Creator")}
                                                                        }
                                                                    }
                                                                    if rep.is_verified {
                                                                        span {
                                                                            title: tr(&ui_lang, "Verified"),
                                                                            style: "display: inline-flex; align-items: center;",
                                                                            IconVerified { size: 12 }
                                                                        }
                                                                    }
                                                                    if !rep.published.is_empty() {
                                                                        span { "· {rep.published}" }
                                                                    }
                                                                }
                                                                if cur_editing.as_ref().is_some_and(|(eid, _)| eid == &rep_id) {
                                                                    div { class: "comment-composer", style: "margin-top: 6px; margin-bottom: 6px;",
                                                                        textarea {
                                                                            class: "comment-textarea",
                                                                            value: "{edit_draft()}",
                                                                            oninput: move |e| edit_draft.set(e.value()),
                                                                        }
                                                                        div { class: "row-gap", style: "justify-content: flex-end; gap: 6px;",
                                                                            button {
                                                                                class: "btn btn-primary",
                                                                                r#type: "button",
                                                                                disabled: edit_saving() || edit_draft().trim().is_empty(),
                                                                                onclick: {
                                                                                    let yt = ctx.yt.clone();
                                                                                    let eid = rep_id.clone();
                                                                                    let ep = cur_editing.as_ref().map(|(_, p)| p.clone()).unwrap_or_default();
                                                                                    move |_| {
                                                                                        let new_txt = edit_draft.peek().trim().to_string();
                                                                                        if new_txt.is_empty() || *edit_saving.peek() {
                                                                                            return;
                                                                                        }
                                                                                        edit_saving.set(true);
                                                                                        comment_err.set(None);
                                                                                        let yt = yt.clone();
                                                                                        let eid = eid.clone();
                                                                                        let ep = ep.clone();
                                                                                        spawn(async move {
                                                                                            match yt.update_comment(&ep, &new_txt).await {
                                                                                                Ok(()) => {
                                                                                                    update_comment_text(&mut comments, &mut replies_map, &eid, &new_txt);
                                                                                                    editing_comment.set(None);
                                                                                                }
                                                                                                Err(e) => comment_err.set(Some(e.to_string())),
                                                                                            }
                                                                                            edit_saving.set(false);
                                                                                        });
                                                                                    }
                                                                                },
                                                                                {if edit_saving() { tr(&ui_lang, "Loading...") } else { tr(&ui_lang, "Save") }}
                                                                            }
                                                                            button {
                                                                                class: "btn",
                                                                                r#type: "button",
                                                                                disabled: edit_saving(),
                                                                                onclick: move |_| editing_comment.set(None),
                                                                                {tr(&ui_lang, "Cancel")}
                                                                            }
                                                                        }
                                                                    }
                                                                } else {
                                                                    {render_comment_body(&rep.text, &rep.emojis, player, nav, ctx.yt.clone())}
                                                                }
                                                                if let Some((img_url, _)) = &rep.image {
                                                                    img {
                                                                        class: "comment-inline-img",
                                                                        src: "{img_url}",
                                                                        loading: "lazy",
                                                                    }
                                                                }
                                                                div { class: "card-sub", style: "margin-top: 4px; align-items: center; gap: 6px;",
                                                                    button {
                                                                        class: if rep.is_liked { "btn btn-active" } else { "btn" },
                                                                        style: "padding: 2px 8px; font-size: 11px;",
                                                                        onclick: {
                                                                            let yt = ctx.yt.clone();
                                                                            let cid_vote = rep_id.clone();
                                                                            let prev_liked = rep.is_liked;
                                                                            let prev_disliked = rep.is_disliked;
                                                                            let prev_likes_text = rep.likes.clone();
                                                                            let like_tok = rep.like_token.clone();
                                                                            let unlike_tok = rep.unlike_token.clone();
                                                                            let ui_lang_vote = ui_lang.clone();
                                                                            move |_| {
                                                                                if !*auth.has_web.peek() {
                                                                                    auth.show_auth_modal.set(true);
                                                                                    return;
                                                                                }
                                                                                let tok = if prev_liked {
                                                                                    unlike_tok.clone()
                                                                                } else {
                                                                                    like_tok.clone()
                                                                                };
                                                                                let Some(tok) = tok else {
                                                                                    comment_err.set(Some(tr(&ui_lang_vote, "Like action is unavailable for this reply.").into()));
                                                                                    return;
                                                                                };
                                                                                comment_err.set(None);
                                                                                let next_liked = !prev_liked;
                                                                                let next_disliked = if next_liked { false } else { prev_disliked };
                                                                                let delta = if next_liked { 1 } else { -1 };
                                                                                let next_likes = adjust_simple_like_text(&prev_likes_text, delta);
                                                                                set_comment_vote(
                                                                                    &mut comments,
                                                                                    &mut replies_map,
                                                                                    &cid_vote,
                                                                                    next_liked,
                                                                                    next_disliked,
                                                                                    Some(next_likes),
                                                                                );
                                                                                let yt = yt.clone();
                                                                                let cid_err = cid_vote.clone();
                                                                                let rollback_likes = prev_likes_text.clone();
                                                                                spawn(async move {
                                                                                    if let Err(e) = yt.comment_action(&tok).await {
                                                                                        set_comment_vote(
                                                                                            &mut comments,
                                                                                            &mut replies_map,
                                                                                            &cid_err,
                                                                                            prev_liked,
                                                                                            prev_disliked,
                                                                                            Some(rollback_likes),
                                                                                        );
                                                                                        comment_err.set(Some(e.to_string()));
                                                                                    }
                                                                                });
                                                                            }
                                                                        },
                                                                        IconThumbUp { size: 12 }
                                                                        if !rep.likes.is_empty() {
                                                                            " {rep.likes}"
                                                                        }
                                                                    }
                                                                    button {
                                                                        class: if rep.is_disliked { "btn btn-active" } else { "btn" },
                                                                        style: "padding: 2px 8px; font-size: 11px;",
                                                                        onclick: {
                                                                            let yt = ctx.yt.clone();
                                                                            let cid_vote = rep_id.clone();
                                                                            let prev_liked = rep.is_liked;
                                                                            let prev_disliked = rep.is_disliked;
                                                                            let prev_likes_text = rep.likes.clone();
                                                                            let dis_tok = rep.dislike_token.clone();
                                                                            let undis_tok = rep.undislike_token.clone();
                                                                            let ui_lang_vote = ui_lang.clone();
                                                                            move |_| {
                                                                                if !*auth.has_web.peek() {
                                                                                    auth.show_auth_modal.set(true);
                                                                                    return;
                                                                                }
                                                                                let tok = if prev_disliked {
                                                                                    undis_tok.clone()
                                                                                } else {
                                                                                    dis_tok.clone()
                                                                                };
                                                                                let Some(tok) = tok else {
                                                                                    comment_err.set(Some(tr(&ui_lang_vote, "Dislike action is unavailable for this reply.").into()));
                                                                                    return;
                                                                                };
                                                                                comment_err.set(None);
                                                                                let next_disliked = !prev_disliked;
                                                                                let next_liked = if next_disliked { false } else { prev_liked };
                                                                                let next_likes = if next_disliked && prev_liked {
                                                                                    Some(adjust_simple_like_text(&prev_likes_text, -1))
                                                                                } else {
                                                                                    None
                                                                                };
                                                                                set_comment_vote(
                                                                                    &mut comments,
                                                                                    &mut replies_map,
                                                                                    &cid_vote,
                                                                                    next_liked,
                                                                                    next_disliked,
                                                                                    next_likes,
                                                                                );
                                                                                let yt = yt.clone();
                                                                                let cid_err = cid_vote.clone();
                                                                                let rollback_likes = prev_likes_text.clone();
                                                                                spawn(async move {
                                                                                    if let Err(e) = yt.comment_action(&tok).await {
                                                                                        set_comment_vote(
                                                                                            &mut comments,
                                                                                            &mut replies_map,
                                                                                            &cid_err,
                                                                                            prev_liked,
                                                                                            prev_disliked,
                                                                                            Some(rollback_likes),
                                                                                        );
                                                                                        comment_err.set(Some(e.to_string()));
                                                                                    }
                                                                                });
                                                                            }
                                                                        },
                                                                        IconThumbDown { size: 12 }
                                                                    }
                                                                    if rep.hearted {
                                                                        span {
                                                                            title: tr(&ui_lang, "Hearted by creator"),
                                                                            style: "display: inline-flex; align-items: center; color: var(--accent);",
                                                                            IconHeart { size: 13 }
                                                                        }
                                                                    }
                                                                    if let Some(rp) = rep_reply_params {
                                                                        button {
                                                                            class: "btn",
                                                                            style: "padding: 2px 8px; font-size: 11px;",
                                                                            onclick: {
                                                                                let cid_parent = cid.clone();
                                                                                let mention = rep_author_name.clone();
                                                                                move |_| {
                                                                                    if !*auth.has_web.peek() {
                                                                                        auth.show_auth_modal.set(true);
                                                                                        return;
                                                                                    }
                                                                                    let prefix = if mention.is_empty() {
                                                                                        String::new()
                                                                                    } else {
                                                                                        format!("@{mention} ")
                                                                                    };
                                                                                    reply_draft.set(prefix);
                                                                                    replying_to.set(Some((cid_parent.clone(), rp.clone())));
                                                                                }
                                                                            },
                                                                            {tr(&ui_lang, "Reply")}
                                                                        }
                                                                    }
                                                                    if (rep.is_owner || rep.edit_params.is_some())
                                                                        && let Some(ep) = rep.edit_params.clone()
                                                                    {
                                                                        button {
                                                                            class: "btn",
                                                                            style: "padding: 2px 8px; font-size: 11px;",
                                                                            onclick: {
                                                                                let eid = rep_id.clone();
                                                                                let orig_txt = rep.text.clone();
                                                                                move |_| {
                                                                                    confirm_delete_id.set(None);
                                                                                    edit_draft.set(orig_txt.clone());
                                                                                    editing_comment.set(Some((eid.clone(), ep.clone())));
                                                                                }
                                                                            },
                                                                            IconEdit { size: 11 }
                                                                            span { {tr(&ui_lang, "Edit")} }
                                                                        }
                                                                    }
                                                                    if (rep.is_owner || rep.delete_token.is_some())
                                                                        && let Some(dtok) = rep.delete_token.clone()
                                                                    {
                                                                        if cur_confirm_del.as_deref() == Some(rep_id.as_str()) {
                                                                            div { class: "confirm-inline", style: "padding: 2px 6px;",
                                                                                button {
                                                                                    class: "btn btn-accent",
                                                                                    style: "padding: 2px 7px; font-size: 11px;",
                                                                                    disabled: cur_deleting.as_deref() == Some(rep_id.as_str()),
                                                                                    onclick: {
                                                                                        let yt = ctx.yt.clone();
                                                                                        let rid_del = rep_id.clone();
                                                                                        move |_| {
                                                                                            deleting_id.set(Some(rid_del.clone()));
                                                                                            comment_err.set(None);
                                                                                            let yt = yt.clone();
                                                                                            let rid_del = rid_del.clone();
                                                                                            let dtok = dtok.clone();
                                                                                            spawn(async move {
                                                                                                match yt.delete_comment(&dtok).await {
                                                                                                    Ok(()) => {
                                                                                                        remove_comment_entry(&mut comments, &mut replies_map, &rid_del);
                                                                                                        confirm_delete_id.set(None);
                                                                                                    }
                                                                                                    Err(e) => comment_err.set(Some(e.to_string())),
                                                                                                }
                                                                                                deleting_id.set(None);
                                                                                            });
                                                                                        }
                                                                                    },
                                                                                    {if cur_deleting.as_deref() == Some(rep_id.as_str()) { tr(&ui_lang, "Deleting...") } else { tr(&ui_lang, "Confirm") }}
                                                                                }
                                                                                button {
                                                                                    class: "btn",
                                                                                    style: "padding: 2px 7px; font-size: 11px;",
                                                                                    onclick: move |_| confirm_delete_id.set(None),
                                                                                    {tr(&ui_lang, "Cancel")}
                                                                                }
                                                                            }
                                                                        } else {
                                                                            button {
                                                                                class: "btn",
                                                                                style: "padding: 2px 8px; font-size: 11px;",
                                                                                onclick: {
                                                                                    let rid_del = rep_id.clone();
                                                                                    move |_| {
                                                                                        editing_comment.set(None);
                                                                                        confirm_delete_id.set(Some(rid_del.clone()));
                                                                                    }
                                                                                },
                                                                                IconTrash { size: 11 }
                                                                                span { {tr(&ui_lang, "Delete")} }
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
                                        if let Some(next_rep_tok) = rep_cont_tok {
                                            div { style: "margin-top: 6px;",
                                                button {
                                                    class: "btn",
                                                    style: "padding: 3px 10px; font-size: 12px;",
                                                    disabled: is_rep_loading,
                                                    onclick: {
                                                        let yt = ctx.yt.clone();
                                                        let cid_more = cid.clone();
                                                        move |_| {
                                                            if replies_loading.peek().contains(&cid_more) {
                                                                return;
                                                            }
                                                            replies_loading.write().insert(cid_more.clone());
                                                            let seq = *load_seq.peek();
                                                            let tok = next_rep_tok.clone();
                                                            let cid_fetch = cid_more.clone();
                                                            let yt = yt.clone();
                                                            spawn(async move {
                                                                match yt.comments(&tok).await {
                                                                    Ok(rep) => {
                                                                        if *load_seq.peek() == seq {
                                                                            replies_map
                                                                                .write()
                                                                                .entry(cid_fetch.clone())
                                                                                .or_default()
                                                                                .extend(rep.comments);
                                                                            if let Some(next_c) = rep.continuation {
                                                                                replies_cont.write().insert(cid_fetch.clone(), next_c);
                                                                            } else {
                                                                                replies_cont.write().remove(&cid_fetch);
                                                                            }
                                                                        }
                                                                    }
                                                                    Err(e) => {
                                                                        if *load_seq.peek() == seq {
                                                                            comment_err.set(Some(e.to_string()));
                                                                        }
                                                                    }
                                                                }
                                                                if *load_seq.peek() == seq {
                                                                    replies_loading.write().remove(&cid_fetch);
                                                                }
                                                            });
                                                        }
                                                    },
                                                    {if is_rep_loading { tr(&ui_lang, "Loading...") } else { tr(&ui_lang, "Load more") }}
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

            if let Some(ctok) = comments_cont() {
                if nav.settings.read().infinite_scroll && !comments_loading() {
                    div { id: "{sentinel_id}", class: "infinite-sentinel" }
                }
                div { class: "center-actions",
                    button {
                        class: "btn",
                        disabled: comments_loading(),
                        onclick: {
                            let mut btn_load = run_load_more_comments.clone();
                            move |_| {
                                inf_triggered.set(Some(ctok.clone()));
                                btn_load(ctok.clone());
                            }
                        },
                        {if comments_loading() { tr(&ui_lang, "Loading...") } else { tr(&ui_lang, "Load more") }}
                    }
                }
            }
        }
        }
    }
}
