use crate::state::{AppContext, AuthState, NavState, PlayerState, Route};
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use yt_core::{ChannelItem, PlaylistItem, PostItem, PostPollChoice, VideoItem};
use yt_services::dearrow_thumbnail_url;
use yt_store::downloads::DownloadRequest;

fn initial_for(name: &str) -> String {
    name.trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

fn copy_to_clipboard(text: &str) {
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

type PlaylistMemberships = Vec<(String, String, bool)>;

fn fetch_video_memberships(
    yt: yt_core::YtClient,
    vid: String,
    track_id: Signal<String>,
    mem_auth_ver: Signal<u64>,
    mut mem_loading: Signal<bool>,
    mut memberships: Signal<Option<Result<PlaylistMemberships, String>>>,
    mut wl_remote_in: Signal<Option<bool>>,
) {
    let req_auth_ver = *mem_auth_ver.peek();
    mem_loading.set(true);
    spawn(async move {
        let res = yt.video_playlist_memberships(&vid).await;
        if *track_id.peek() != vid || *mem_auth_ver.peek() != req_auth_ver {
            return;
        }
        match res {
            Ok(items) => {
                let mut wl_flag = None;
                let mut filtered = Vec::with_capacity(items.len());
                for (pid, pname, sel) in items {
                    if pid == "WL" {
                        wl_flag = Some(sel);
                    } else if pid != "LL" && !pid.is_empty() {
                        filtered.push((pid, pname, sel));
                    }
                }
                if let Some(sel) = wl_flag {
                    wl_remote_in.set(Some(sel));
                }
                memberships.set(Some(Ok(filtered)));
            }
            Err(e) => {
                memberships.set(Some(Err(e.to_string())));
            }
        }
        mem_loading.set(false);
    });
}

#[component]
pub fn VideoCard(
    video: VideoItem,
    on_open: EventHandler<VideoItem>,
    on_channel: EventHandler<String>,
) -> Element {
    let ctx = use_context::<AppContext>();
    let mut nav = use_context::<NavState>();
    let mut auth = use_context::<AuthState>();
    let mut player = use_context::<PlayerState>();
    let card_cfg = use_memo(move || {
        let s = nav.settings.read();
        (s.ui_language.clone(), s.dearrow_titles, s.dearrow_thumbnails)
    });
    let (ui_lang, dearrow_titles, dearrow_thumbnails) = card_cfg();
    let video_rc = Rc::new(video);

    let mut track_id = use_signal(|| video_rc.id.clone());
    let mut hovered = use_signal(|| false);
    let mut menu_open = use_signal(|| false);
    let mut show_pl_sub = use_signal(|| false);
    let mut menu_feedback = use_signal(|| None::<String>);
    let mut memberships = use_signal(|| None::<Result<PlaylistMemberships, String>>);
    let mut mem_loading = use_signal(|| false);
    let mut mem_auth_ver = use_signal(|| *auth.version.peek());
    let mut wl_remote_in = use_signal(|| None::<bool>);
    let mut wl_busy = use_signal(|| false);
    let mut pl_busy = use_signal(HashSet::<String>::new);
    let mut preview_failed = use_signal(|| false);

    if *track_id.peek() != video_rc.id {
        track_id.set(video_rc.id.clone());
        hovered.set(false);
        menu_open.set(false);
        show_pl_sub.set(false);
        menu_feedback.set(None);
        wl_remote_in.set(None);
        wl_busy.set(false);
        pl_busy.write().clear();
        memberships.set(None);
        mem_loading.set(false);
        preview_failed.set(false);
    }

    let mut prev_preview = use_signal(|| video_rc.preview_thumb.clone());
    if *prev_preview.peek() != video_rc.preview_thumb {
        prev_preview.set(video_rc.preview_thumb.clone());
        preview_failed.set(false);
    }

    let cur_auth_ver = *auth.version.read();
    if cur_auth_ver != *mem_auth_ver.peek() {
        mem_auth_ver.set(cur_auth_ver);
        memberships.set(None);
        mem_loading.set(false);
        wl_remote_in.set(None);
        wl_busy.set(false);
        pl_busy.write().clear();
        menu_feedback.set(None);
    }

    let mut prev_escape = use_signal(|| *nav.escape_tick.peek());
    let mut prev_menu_open = use_signal(|| false);
    use_effect(move || {
        let open = menu_open();
        if !open {
            prev_menu_open.set(false);
            return;
        }
        if !*prev_menu_open.peek() {
            prev_menu_open.set(true);
            prev_escape.set(*nav.escape_tick.peek());
        }
        let esc = *nav.escape_tick.read();
        if esc != *prev_escape.peek() {
            prev_escape.set(esc);
            menu_open.set(false);
            show_pl_sub.set(false);
        }
    });

    let ctx_branding = ctx.clone();
    let branding = use_resource(move || {
        let id = track_id();
        let (_, dt, dth) = card_cfg();
        let services = (dt || dth).then(|| ctx_branding.services.clone());
        async move {
            let services = services?;
            if let Some(cached) = services.branding_cached(&id) {
                return cached;
            }
            services.dearrow_branding(&id).await
        }
    });

    let b = branding.read().as_ref().and_then(|x| x.as_ref()).cloned();
    let display_title = if dearrow_titles {
        b.as_ref()
            .and_then(|x| x.title.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| video_rc.title.clone())
    } else {
        video_rc.title.clone()
    };
    let display_thumb = if dearrow_thumbnails {
        b.as_ref()
            .and_then(|x| x.thumbnail_time)
            .map(|t| dearrow_thumbnail_url(&video_rc.id, t))
            .unwrap_or_else(|| video_rc.thumbnail.clone())
    } else {
        video_rc.thumbnail.clone()
    };

    let mut thumb_failed = use_signal(|| false);
    let mut prev_thumb = use_signal(|| display_thumb.clone());
    if *prev_thumb.peek() != display_thumb {
        prev_thumb.set(display_thumb.clone());
        thumb_failed.set(false);
    }

    let mut avatar_failed = use_signal(|| false);
    let mut prev_avatar = use_signal(|| video_rc.channel_avatar.clone());
    if *prev_avatar.peek() != video_rc.channel_avatar {
        prev_avatar.set(video_rc.channel_avatar.clone());
        avatar_failed.set(false);
    }

    let pct = video_rc
        .watched_percent
        .filter(|&p| p >= 2)
        .map(|p| (p as f64).clamp(2.0, 100.0));

    let has_web = *auth.has_web.read();
    let signed_in = *auth.signed_in.read();
    let in_wl = has_web && wl_remote_in() == Some(true);

    let vid_open = Rc::clone(&video_rc);
    let vid_next = Rc::clone(&video_rc);
    let vid_end = Rc::clone(&video_rc);
    let vid_wl = Rc::clone(&video_rc);
    let vid_menu_wl = Rc::clone(&video_rc);
    let vid_menu_next = Rc::clone(&video_rc);
    let vid_menu_end = Rc::clone(&video_rc);
    let vid_menu_dl_best = Rc::clone(&video_rc);
    let vid_menu_dl_audio = Rc::clone(&video_rc);
    let vid_menu_pl = Rc::clone(&video_rc);
    let ch_id = video_rc.channel_id.clone();
    let ch_id_menu = video_rc.channel_id.clone();
    let ch_initial = initial_for(&video_rc.channel_name);
    let video_url = if video_rc.is_short {
        format!("https://youtube.com/shorts/{}", video_rc.id)
    } else {
        format!("https://www.youtube.com/watch?v={}", video_rc.id)
    };

    let has_channel_name = !video_rc.channel_name.trim().is_empty();
    let views_opt = video_rc.views_text.as_deref().filter(|s| !s.trim().is_empty());
    let pub_opt = video_rc
        .published_text
        .as_deref()
        .filter(|s| !s.trim().is_empty());

    let avatar_src = video_rc
        .channel_avatar
        .as_deref()
        .filter(|s| !s.trim().is_empty());

    rsx! {
        div {
            class: if menu_open() { "video-card has-open-menu" } else { "video-card" },
            onclick: move |_| on_open.call((*vid_open).clone()),
            div {
                class: "thumb-wrap",
                onmouseenter: move |_| hovered.set(true),
                onmouseleave: move |_| hovered.set(false),
                if !display_thumb.trim().is_empty() && !thumb_failed() {
                    img {
                        class: "thumb-img",
                        src: "{display_thumb}",
                        loading: "lazy",
                        decoding: "async",
                        alt: "{display_title}",
                        onerror: move |_| thumb_failed.set(true),
                    }
                } else {
                    div {
                        class: "thumb-img empty-thumb-fallback",
                        {crate::i18n::tr(&ui_lang, "No thumbnail")}
                    }
                }
                if hovered()
                    && !preview_failed()
                    && let Some(preview) = video_rc.preview_thumb.as_deref().filter(|s| !s.trim().is_empty())
                {
                    img {
                        class: "card-preview-img",
                        src: "{preview}",
                        loading: "lazy",
                        decoding: "async",
                        alt: "",
                        onerror: move |_| preview_failed.set(true),
                    }
                }
                div { class: "card-thumb-actions",
                    button {
                        class: "thumb-mini-btn",
                        r#type: "button",
                        disabled: wl_busy(),
                        style: "display: inline-flex; align-items: center; justify-content: center;",
                        title: if in_wl {
                            crate::i18n::tr(&ui_lang, "Remove from Watch Later")
                        } else {
                            crate::i18n::tr(&ui_lang, "Watch Later")
                        },
                        aria_label: if in_wl {
                            crate::i18n::tr(&ui_lang, "Remove from Watch Later")
                        } else {
                            crate::i18n::tr(&ui_lang, "Watch Later")
                        },
                        onclick: {
                            let yt = ctx.yt.clone();
                            move |e: MouseEvent| {
                                e.stop_propagation();
                                if !*auth.has_web.peek() {
                                    if *auth.signed_in.peek() {
                                        auth.open_connect_method();
                                    } else {
                                        auth.open_add_account();
                                    }
                                    return;
                                }
                                if *wl_busy.peek() {
                                    return;
                                }
                                let currently_in = *wl_remote_in.peek() == Some(true);
                                wl_busy.set(true);
                                menu_feedback.set(None);
                                let yt = yt.clone();
                                let vid_id = vid_wl.id.clone();
                                let req_auth_ver = *mem_auth_ver.peek();
                                spawn(async move {
                                    let res = if currently_in {
                                        yt.playlist_remove_video_by_id("WL", &vid_id).await
                                    } else {
                                        yt.playlist_add_videos("WL", &[vid_id.as_str()]).await
                                    };
                                    if *track_id.peek() != vid_id
                                        || *mem_auth_ver.peek() != req_auth_ver
                                    {
                                        return;
                                    }
                                    wl_busy.set(false);
                                    match res {
                                        Ok(()) => {
                                            let next_state = !currently_in;
                                            wl_remote_in.set(Some(next_state));
                                            let lang = nav.settings.peek().ui_language.clone();
                                            let msg = if next_state {
                                                crate::i18n::tr(&lang, "Saved to Watch Later")
                                            } else {
                                                crate::i18n::tr(&lang, "Removed from playlist")
                                            };
                                            nav.show_toast(msg, false);
                                        }
                                        Err(e) => {
                                            tracing::warn!(video_id = %vid_id, error = %e, "Watch Later toggle failed");
                                            let msg = e.to_string();
                                            nav.show_toast(msg.clone(), true);
                                            menu_feedback.set(Some(msg));
                                        }
                                    }
                                });
                            }
                        },
                        if in_wl {
                            IconCheck { size: 14 }
                        } else {
                            IconWatchLater { size: 14 }
                        }
                    }
                    button {
                        class: "thumb-mini-btn",
                        r#type: "button",
                        style: "display: inline-flex; align-items: center; justify-content: center;",
                        title: crate::i18n::tr(&ui_lang, "Play Next"),
                        aria_label: crate::i18n::tr(&ui_lang, "Play Next"),
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            player.enqueue_next((*vid_next).clone());
                            let lang = nav.settings.peek().ui_language.clone();
                            nav.show_toast(crate::i18n::tr(&lang, "Play Next"), false);
                        },
                        IconPlayNext { size: 14 }
                    }
                    button {
                        class: "thumb-mini-btn",
                        r#type: "button",
                        style: "display: inline-flex; align-items: center; justify-content: center;",
                        title: crate::i18n::tr(&ui_lang, "Add to Queue"),
                        aria_label: crate::i18n::tr(&ui_lang, "Add to Queue"),
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            player.enqueue_end((*vid_end).clone());
                            let lang = nav.settings.peek().ui_language.clone();
                            nav.show_toast(crate::i18n::tr(&lang, "Added to queue"), false);
                        },
                        IconQueue { size: 14 }
                    }
                }
                if video_rc.is_live {
                    span { class: "badge-duration badge-live", {crate::i18n::tr(&ui_lang, "LIVE")} }
                } else if video_rc.is_upcoming {
                    span { class: "badge-duration", {crate::i18n::tr(&ui_lang, "UPCOMING")} }
                } else if let Some(dur) = &video_rc.duration_text {
                    span { class: "badge-duration", "{dur}" }
                }
                if let Some(w) = pct {
                    div { class: "progress-track",
                        div { class: "progress-fill", style: "width: {w:.1}%;" }
                    }
                }
            }
            div { class: "card-meta",
                if let Some(av) = avatar_src && !avatar_failed() {
                    img {
                        class: "avatar-sm",
                        src: "{av}",
                        loading: "lazy",
                        decoding: "async",
                        style: if ch_id.is_some() { "cursor: pointer;" } else { "" },
                        onerror: move |_| avatar_failed.set(true),
                        onclick: {
                            let ch = ch_id.clone();
                            move |e: MouseEvent| {
                                e.stop_propagation();
                                if let Some(cid) = &ch {
                                    on_channel.call(cid.clone());
                                }
                            }
                        }
                    }
                } else if has_channel_name || ch_id.is_some() {
                    div {
                        class: "avatar-sm",
                        style: if ch_id.is_some() {
                            "display: inline-flex; align-items: center; justify-content: center; font-size: 0.8125rem; font-weight: 700; color: var(--text-muted); cursor: pointer;"
                        } else {
                            "display: inline-flex; align-items: center; justify-content: center; font-size: 0.8125rem; font-weight: 700; color: var(--text-muted);"
                        },
                        onclick: {
                            let ch = ch_id.clone();
                            move |e: MouseEvent| {
                                e.stop_propagation();
                                if let Some(cid) = &ch {
                                    on_channel.call(cid.clone());
                                }
                            }
                        },
                        "{ch_initial}"
                    }
                }
                div { class: "card-text",
                    div { class: "card-title", title: "{display_title}", "{display_title}" }
                    div { class: "card-sub",
                        if has_channel_name {
                            span {
                                class: if ch_id.is_some() { "link-muted" } else { "" },
                                style: if ch_id.is_some() {
                                    "cursor: pointer; display: inline-flex; align-items: center; gap: 3px;"
                                } else {
                                    "display: inline-flex; align-items: center; gap: 3px;"
                                },
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    if let Some(cid) = &ch_id {
                                        on_channel.call(cid.clone());
                                    }
                                },
                                span { "{video_rc.channel_name}" }
                                if video_rc.is_verified {
                                    span {
                                        style: "display: inline-flex; align-items: center;",
                                        title: crate::i18n::tr(&ui_lang, "Verified"),
                                        IconVerified { size: 13 }
                                    }
                                }
                            }
                        }
                        if let Some(views) = views_opt {
                            if has_channel_name {
                                span { "· {views}" }
                            } else {
                                span { "{views}" }
                            }
                        }
                        if let Some(pub_t) = pub_opt {
                            if has_channel_name || views_opt.is_some() {
                                span { "· {pub_t}" }
                            } else {
                                span { "{pub_t}" }
                            }
                        }
                    }
                }
                div { class: "card-menu-anchor",
                    button {
                        class: "card-menu-btn",
                        r#type: "button",
                        title: crate::i18n::tr(&ui_lang, "More actions"),
                        aria_label: crate::i18n::tr(&ui_lang, "More actions"),
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            let next = !*menu_open.peek();
                            menu_open.set(next);
                            if !next {
                                show_pl_sub.set(false);
                                menu_feedback.set(None);
                            }
                        },
                        IconMoreVert { size: 18 }
                    }

                    if menu_open() {
                        div {
                            style: "position: fixed; inset: 0; z-index: 45;",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                menu_open.set(false);
                                show_pl_sub.set(false);
                            },
                        }
                        div {
                            class: "card-menu-pop",
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            button {
                                class: "popover-item",
                                r#type: "button",
                                disabled: wl_busy(),
                                onclick: {
                                    let yt = ctx.yt.clone();
                                    let vid = vid_menu_wl.clone();
                                    move |_| {
                                        menu_open.set(false);
                                        show_pl_sub.set(false);
                                        if !*auth.has_web.peek() {
                                            if *auth.signed_in.peek() {
                                                auth.open_connect_method();
                                            } else {
                                                auth.open_add_account();
                                            }
                                            return;
                                        }
                                        if *wl_busy.peek() {
                                            return;
                                        }
                                        let currently_in = *wl_remote_in.peek() == Some(true);
                                        wl_busy.set(true);
                                        menu_feedback.set(None);
                                        let yt = yt.clone();
                                        let video_id = vid.id.clone();
                                        let req_auth_ver = *mem_auth_ver.peek();
                                        spawn(async move {
                                            let res = if currently_in {
                                                yt.playlist_remove_video_by_id("WL", &video_id)
                                                    .await
                                            } else {
                                                yt.playlist_add_videos("WL", &[video_id.as_str()])
                                                    .await
                                            };
                                            if *track_id.peek() != video_id
                                                || *mem_auth_ver.peek() != req_auth_ver
                                            {
                                                return;
                                            }
                                            wl_busy.set(false);
                                            match res {
                                                Ok(()) => {
                                                    let next_state = !currently_in;
                                                    wl_remote_in.set(Some(next_state));
                                                    let lang = nav.settings.peek().ui_language.clone();
                                                    let msg = if next_state {
                                                        crate::i18n::tr(&lang, "Saved to Watch Later")
                                                    } else {
                                                        crate::i18n::tr(&lang, "Removed from playlist")
                                                    };
                                                    nav.show_toast(msg, false);
                                                }
                                                Err(e) => {
                                                    tracing::warn!(video_id = %video_id, error = %e, "Watch Later toggle failed");
                                                    let msg = e.to_string();
                                                    nav.show_toast(msg.clone(), true);
                                                    menu_feedback.set(Some(msg));
                                                }
                                            }
                                        });
                                    }
                                },
                                span { style: "display: inline-flex; align-items: center; gap: 8px;",
                                    IconWatchLater { size: 15 }
                                    span {
                                        if in_wl {
                                            {crate::i18n::tr(&ui_lang, "Remove from Watch Later")}
                                        } else {
                                            {crate::i18n::tr(&ui_lang, "Save to Watch Later")}
                                        }
                                    }
                                }
                            }

                            button {
                                class: "popover-item",
                                r#type: "button",
                                onclick: {
                                    let yt = ctx.yt.clone();
                                    let vid = vid_menu_pl.id.clone();
                                    move |_| {
                                        let next = !*show_pl_sub.peek();
                                        show_pl_sub.set(next);
                                        if next
                                            && *auth.has_web.peek()
                                            && memberships.peek().is_none()
                                            && !*mem_loading.peek()
                                        {
                                            menu_feedback.set(None);
                                            fetch_video_memberships(
                                                yt.clone(),
                                                vid.clone(),
                                                track_id,
                                                mem_auth_ver,
                                                mem_loading,
                                                memberships,
                                                wl_remote_in,
                                            );
                                        }
                                    }
                                },
                                span { style: "display: inline-flex; align-items: center; gap: 8px;",
                                    IconPlaylists { size: 15 }
                                    span { {crate::i18n::tr(&ui_lang, "Save to playlist")} }
                                }
                                if show_pl_sub() {
                                    IconChevronUp { size: 14 }
                                } else {
                                    IconChevronDown { size: 14 }
                                }
                            }

                            if show_pl_sub() {
                                div {
                                    style: "padding: 0.25rem 0.375rem; margin: 0.125rem 0 0.25rem; border-top: 1px solid var(--border); border-bottom: 1px solid var(--border); max-height: 9.375rem; overflow-y: auto;",
                                    if !has_web {
                                        button {
                                            class: "popover-item",
                                            r#type: "button",
                                            style: "font-size: 0.78125rem; padding: 0.3125rem 0.5rem;",
                                            onclick: move |_| {
                                                menu_open.set(false);
                                                show_pl_sub.set(false);
                                                if *auth.signed_in.peek() {
                                                    auth.open_connect_method();
                                                } else {
                                                    auth.open_add_account();
                                                }
                                            },
                                            span {
                                                if signed_in {
                                                    {crate::i18n::tr(&ui_lang, "Connect Browser or Cookies to manage playlists")}
                                                } else {
                                                    {crate::i18n::tr(&ui_lang, "Sign in")}
                                                }
                                            }
                                        }
                                    } else if mem_loading() {
                                        div {
                                            class: "card-sub",
                                            style: "padding: 0.3125rem 0.5rem; font-size: 0.75rem;",
                                            {crate::i18n::tr(&ui_lang, "Loading...")}
                                        }
                                    } else {
                                        match memberships.read().clone() {
                                            Some(Ok(pls)) => {
                                                if pls.is_empty() {
                                                    rsx! {
                                                        div {
                                                            class: "card-sub",
                                                            style: "padding: 0.3125rem 0.5rem; font-size: 0.75rem;",
                                                            {crate::i18n::tr(&ui_lang, "No YouTube playlists found.")}
                                                        }
                                                    }
                                                } else {
                                                    rsx! {
                                                        for (pid, pname, selected) in pls.into_iter() {
                                                            {
                                                                let yt_pl = ctx.yt.clone();
                                                                let vid_id = vid_menu_pl.id.clone();
                                                                let pid_btn = pid.clone();
                                                                let pname_btn = pname.clone();
                                                                let is_pl_busy = pl_busy.read().contains(&pid);
                                                                rsx! {
                                                                    button {
                                                                        class: "popover-item",
                                                                        key: "card-pl-{pid}",
                                                                        r#type: "button",
                                                                        disabled: is_pl_busy,
                                                                        style: "font-size: 0.78125rem; padding: 0.3125rem 0.5rem;",
                                                                        onclick: move |_| {
                                                                            if pl_busy.peek().contains(&pid_btn) {
                                                                                return;
                                                                            }
                                                                            menu_feedback.set(None);
                                                                            let yt = yt_pl.clone();
                                                                            let pid_req = pid_btn.clone();
                                                                            let pname_toast = pname_btn.clone();
                                                                            let vid_req = vid_id.clone();
                                                                            let req_auth_ver = *mem_auth_ver.peek();
                                                                            let currently_selected = memberships
                                                                                .peek()
                                                                                .as_ref()
                                                                                .and_then(|r| r.as_ref().ok())
                                                                                .and_then(|list| {
                                                                                    list.iter()
                                                                                        .find(|(id, _, _)| id == &pid_req)
                                                                                        .map(|(_, _, sel)| *sel)
                                                                                })
                                                                                .unwrap_or(selected);
                                                                            let next_selected = !currently_selected;
                                                                            pl_busy.write().insert(pid_req.clone());
                                                                            if let Some(Ok(list)) =
                                                                                memberships.write().as_mut()
                                                                            {
                                                                                for (id, _, sel) in list.iter_mut() {
                                                                                    if id == &pid_req {
                                                                                        *sel = next_selected;
                                                                                    }
                                                                                }
                                                                            }
                                                                            spawn(async move {
                                                                                let res = if currently_selected {
                                                                                    yt.playlist_remove_video_by_id(&pid_req, &vid_req).await
                                                                                } else {
                                                                                    yt.playlist_add_videos(&pid_req, &[vid_req.as_str()]).await
                                                                                };
                                                                                if *track_id.peek() != vid_req
                                                                                    || *mem_auth_ver.peek() != req_auth_ver
                                                                                {
                                                                                    return;
                                                                                }
                                                                                pl_busy.write().remove(&pid_req);
                                                                                let lang = nav.settings.peek().ui_language.clone();
                                                                                match res {
                                                                                    Ok(()) => {
                                                                                        let prefix = if next_selected {
                                                                                            crate::i18n::tr(&lang, "Saved to YouTube playlist")
                                                                                        } else {
                                                                                            crate::i18n::tr(&lang, "Removed from playlist")
                                                                                        };
                                                                                        nav.show_toast(format!("{prefix}: {pname_toast}"), false);
                                                                                    }
                                                                                    Err(e) => {
                                                                                        if let Some(Ok(list)) =
                                                                                            memberships.write().as_mut()
                                                                                        {
                                                                                            for (id, _, sel) in list.iter_mut() {
                                                                                                if id == &pid_req {
                                                                                                    *sel = currently_selected;
                                                                                                }
                                                                                            }
                                                                                        }
                                                                                        let msg = e.to_string();
                                                                                        menu_feedback.set(Some(msg.clone()));
                                                                                        nav.show_toast(msg, true);
                                                                                    }
                                                                                }
                                                                            });
                                                                        },
                                                                        span { style: "overflow: hidden; text-overflow: ellipsis; white-space: nowrap;", "{pname}" }
                                                                        if selected {
                                                                            IconCheck { size: 14 }
                                                                        } else {
                                                                            IconPlus { size: 14 }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            Some(Err(err)) => rsx! {
                                                div {
                                                    class: "card-sub",
                                                    style: "padding: 0.3125rem 0.5rem; font-size: 0.75rem; color: var(--err-text);",
                                                    "{err}"
                                                }
                                                button {
                                                    class: "popover-item",
                                                    r#type: "button",
                                                    style: "font-size: 0.75rem; padding: 0.25rem 0.5rem;",
                                                    onclick: {
                                                        let yt = ctx.yt.clone();
                                                        let vid = vid_menu_pl.id.clone();
                                                        move |_| {
                                                            if !*mem_loading.peek() && *auth.has_web.peek() {
                                                                menu_feedback.set(None);
                                                                fetch_video_memberships(
                                                                    yt.clone(),
                                                                    vid.clone(),
                                                                    track_id,
                                                                    mem_auth_ver,
                                                                    mem_loading,
                                                                    memberships,
                                                                    wl_remote_in,
                                                                );
                                                            }
                                                        }
                                                    },
                                                    span { {crate::i18n::tr(&ui_lang, "Retry")} }
                                                }
                                            },
                                            None => rsx! {},
                                        }
                                    }
                                }
                            }

                            button {
                                class: "popover-item",
                                r#type: "button",
                                onclick: move |_| {
                                    player.enqueue_next((*vid_menu_next).clone());
                                    let lang = nav.settings.peek().ui_language.clone();
                                    nav.show_toast(crate::i18n::tr(&lang, "Play Next"), false);
                                    menu_open.set(false);
                                    show_pl_sub.set(false);
                                },
                                span { style: "display: inline-flex; align-items: center; gap: 0.5rem;",
                                    IconPlayNext { size: 15 }
                                    span { {crate::i18n::tr(&ui_lang, "Play Next")} }
                                }
                            }

                            button {
                                class: "popover-item",
                                r#type: "button",
                                onclick: move |_| {
                                    player.enqueue_end((*vid_menu_end).clone());
                                    let lang = nav.settings.peek().ui_language.clone();
                                    nav.show_toast(crate::i18n::tr(&lang, "Added to queue"), false);
                                    menu_open.set(false);
                                    show_pl_sub.set(false);
                                },
                                span { style: "display: inline-flex; align-items: center; gap: 8px;",
                                    IconQueue { size: 15 }
                                    span { {crate::i18n::tr(&ui_lang, "Add to Queue")} }
                                }
                            }

                            button {
                                class: "popover-item",
                                r#type: "button",
                                onclick: {
                                    let downloads = Arc::clone(&ctx.downloads);
                                    let dup_msg = crate::i18n::tr(&ui_lang, "Already queued or downloaded").to_string();
                                    move |_| {
                                        let st = nav.settings.peek().clone();
                                        let audio_lang = (!st.original_audio && !st.language.is_empty())
                                            .then(|| st.language.clone());
                                        let queued = downloads.enqueue(DownloadRequest {
                                            video: (*vid_menu_dl_best).clone(),
                                            audio_only: false,
                                            max_height: 0,
                                            audio_lang,
                                            codec_pref: st.codec_pref.clone(),
                                        });
                                        if queued {
                                            menu_open.set(false);
                                            show_pl_sub.set(false);
                                        } else {
                                            menu_feedback.set(Some(dup_msg.clone()));
                                        }
                                    }
                                },
                                span { style: "display: inline-flex; align-items: center; gap: 8px;",
                                    IconDownload { size: 15 }
                                    span { {crate::i18n::tr(&ui_lang, "Download Best")} }
                                }
                            }

                            button {
                                class: "popover-item",
                                r#type: "button",
                                onclick: {
                                    let downloads = Arc::clone(&ctx.downloads);
                                    let dup_msg = crate::i18n::tr(&ui_lang, "Already queued or downloaded").to_string();
                                    move |_| {
                                        let st = nav.settings.peek().clone();
                                        let audio_lang = (!st.original_audio && !st.language.is_empty())
                                            .then(|| st.language.clone());
                                        let queued = downloads.enqueue(DownloadRequest {
                                            video: (*vid_menu_dl_audio).clone(),
                                            audio_only: true,
                                            max_height: 0,
                                            audio_lang,
                                            codec_pref: st.codec_pref.clone(),
                                        });
                                        if queued {
                                            menu_open.set(false);
                                            show_pl_sub.set(false);
                                        } else {
                                            menu_feedback.set(Some(dup_msg.clone()));
                                        }
                                    }
                                },
                                span { style: "display: inline-flex; align-items: center; gap: 8px;",
                                    IconAudioOnly { size: 15 }
                                    span { {crate::i18n::tr(&ui_lang, "Download Audio")} }
                                }
                            }

                            button {
                                class: "popover-item",
                                r#type: "button",
                                onclick: move |_| {
                                    copy_to_clipboard(&video_url);
                                    let lang = nav.settings.peek().ui_language.clone();
                                    nav.show_toast(crate::i18n::tr(&lang, "Link copied"), false);
                                    menu_open.set(false);
                                    show_pl_sub.set(false);
                                },
                                span { style: "display: inline-flex; align-items: center; gap: 8px;",
                                    IconCopy { size: 15 }
                                    span { {crate::i18n::tr(&ui_lang, "Copy link")} }
                                }
                            }

                            if let Some(cid) = ch_id_menu.clone() {
                                button {
                                    class: "popover-item",
                                    r#type: "button",
                                    onclick: move |_| {
                                        menu_open.set(false);
                                        show_pl_sub.set(false);
                                        on_channel.call(cid.clone());
                                    },
                                    span { style: "display: inline-flex; align-items: center; gap: 8px;",
                                        IconExternalLink { size: 15 }
                                        span { {crate::i18n::tr(&ui_lang, "Go to channel")} }
                                    }
                                }
                            }

                            if let Some(msg) = menu_feedback() {
                                div {
                                    class: "card-sub",
                                    style: "padding: 0.25rem 0.5rem; font-size: 0.71875rem; color: var(--info);",
                                    "{msg}"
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
pub fn ShortCard(video: VideoItem, on_open: EventHandler<VideoItem>) -> Element {
    let ctx = use_context::<AppContext>();
    let nav = use_context::<NavState>();
    let card_cfg = use_memo(move || {
        let s = nav.settings.read();
        (s.ui_language.clone(), s.dearrow_titles, s.dearrow_thumbnails)
    });
    let (ui_lang, dearrow_titles, _dearrow_thumbnails) = card_cfg();

    let mut track_id = use_signal(|| video.id.clone());
    if *track_id.peek() != video.id {
        track_id.set(video.id.clone());
    }

    let ctx_branding = ctx.clone();
    let branding = use_resource(move || {
        let id = track_id();
        let (_, dt, _) = card_cfg();
        let services = dt.then(|| ctx_branding.services.clone());
        async move {
            let services = services?;
            if let Some(cached) = services.branding_cached(&id) {
                return cached;
            }
            services.dearrow_branding(&id).await
        }
    });

    let b = branding.read().as_ref().and_then(|x| x.as_ref()).cloned();
    let display_title = if dearrow_titles {
        b.as_ref()
            .and_then(|x| x.title.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| video.title.clone())
    } else {
        video.title.clone()
    };

    let mut thumb_failed = use_signal(|| false);
    let mut prev_thumb = use_signal(|| video.thumbnail.clone());
    if *prev_thumb.peek() != video.thumbnail {
        prev_thumb.set(video.thumbnail.clone());
        thumb_failed.set(false);
    }

    let vid_open = video.clone();
    let views_opt = video.views_text.as_deref().filter(|s| !s.trim().is_empty());

    rsx! {
        div {
            class: "short-card",
            onclick: move |_| on_open.call(vid_open.clone()),
            div { class: "short-thumb-wrap",
                if !video.thumbnail.trim().is_empty() && !thumb_failed() {
                    img {
                        src: "{video.thumbnail}",
                        loading: "lazy",
                        decoding: "async",
                        alt: "{display_title}",
                        onerror: move |_| thumb_failed.set(true),
                    }
                } else {
                    div {
                        class: "empty-thumb-fallback",
                        style: "width: 100%; height: 100%;",
                        {crate::i18n::tr(&ui_lang, "Short")}
                    }
                }
                span {
                    class: "badge-duration",
                    style: "display: inline-flex; align-items: center; gap: 3px;",
                    IconShorts { size: 12 }
                }
            }
            div { class: "card-title", title: "{display_title}", "{display_title}" }
            if let Some(views) = views_opt {
                div { class: "card-sub", "{views}" }
            }
        }
    }
}

#[component]
pub fn ChannelCard(channel: ChannelItem, on_open: EventHandler<String>) -> Element {
    let ctx = use_context::<AppContext>();
    let mut nav = use_context::<NavState>();
    let mut auth = use_context::<AuthState>();
    let ui_lang = nav.settings.read().ui_language.clone();

    let signed_in = *auth.signed_in.read();
    let subscribed = signed_in && auth.is_channel_subscribed(&channel.id);

    let cid = channel.id.clone();
    let mut sub_busy = use_signal(|| false);
    let mut prev_cid = use_signal(|| channel.id.clone());
    if *prev_cid.peek() != channel.id {
        prev_cid.set(channel.id.clone());
        sub_busy.set(false);
    }
    let mut avatar_failed = use_signal(|| false);
    let mut prev_avatar = use_signal(|| channel.avatar.clone());
    if *prev_avatar.peek() != channel.avatar {
        prev_avatar.set(channel.avatar.clone());
        avatar_failed.set(false);
    }
    let ch_initial = initial_for(&channel.name);
    let handle_opt = channel.handle.as_deref().filter(|s| !s.trim().is_empty());
    let subs_opt = channel
        .subscribers_text
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let avatar_src = channel.avatar.as_deref().filter(|s| !s.trim().is_empty());

    rsx! {
        div {
            class: "panel-card row-gap",
            style: "cursor: pointer;",
            onclick: move |_| on_open.call(cid.clone()),
            if let Some(av) = avatar_src && !avatar_failed() {
                img {
                    class: "avatar-lg",
                    src: "{av}",
                    loading: "lazy",
                    decoding: "async",
                    onerror: move |_| avatar_failed.set(true),
                }
            } else {
                div {
                    class: "avatar-lg",
                    style: "display: inline-flex; align-items: center; justify-content: center; font-size: 1.375rem; font-weight: 700; color: var(--text-muted); flex-shrink: 0;",
                    "{ch_initial}"
                }
            }
            div { style: "min-width: 0; flex: 1;",
                div { class: "row-gap", style: "gap: 0.375rem;",
                    span { style: "font-weight: 700; font-size: 1rem;", "{channel.name}" }
                    if channel.is_verified {
                        span {
                            style: "display: inline-flex; align-items: center; color: var(--text-muted);",
                            title: crate::i18n::tr(&ui_lang, "Verified"),
                            IconVerified { size: 15 }
                        }
                    }
                }
                if handle_opt.is_some() || subs_opt.is_some() {
                    div { class: "card-sub",
                        if let Some(h) = handle_opt {
                            span { "{h}" }
                        }
                        if let Some(subs) = subs_opt {
                            if handle_opt.is_some() {
                                span { "· {subs}" }
                            } else {
                                span { "{subs}" }
                            }
                        }
                    }
                }
                if let Some(desc) = &channel.description {
                    div { class: "card-sub", style: "margin-top: 4px;", "{desc}" }
                }
            }
            button {
                class: if subscribed { "btn" } else { "btn btn-primary" },
                r#type: "button",
                disabled: sub_busy(),
                style: "flex-shrink: 0;",
                onclick: {
                    let ctx_sub = ctx.clone();
                    let yt = ctx.yt.clone();
                    let ch_sub = channel.clone();
                    move |e: MouseEvent| {
                        e.stop_propagation();
                        if !yt.is_signed_in() {
                            auth.open_add_account();
                            return;
                        }
                        if *sub_busy.peek() {
                            return;
                        }
                        sub_busy.set(true);
                        let prev = auth.is_channel_subscribed(&ch_sub.id);
                        let next = !prev;
                        auth.set_channel_subscribed(ch_sub.clone(), next);
                        if !next {
                            ctx_sub.feed_snapshots.lock().remove("subscriptions");
                        }
                        nav.bump_subs();
                        let yt = yt.clone();
                        let ch_roll = ch_sub.clone();
                        let expected_gen = yt.auth_generation();
                        spawn(async move {
                            let res = yt.set_subscribed(&ch_roll.id, next).await;
                            if *prev_cid.peek() == ch_roll.id {
                                sub_busy.set(false);
                            }
                            if let Err(err) = res
                                && yt.auth_generation() == expected_gen
                            {
                                auth.set_channel_subscribed(ch_roll, prev);
                                nav.bump_subs();
                                nav.show_toast(err.to_string(), true);
                            }
                        });
                    }
                },
                {if subscribed { crate::i18n::tr(&ui_lang, "Subscribed") } else { crate::i18n::tr(&ui_lang, "Subscribe") }}
            }
        }
    }
}

#[component]
pub fn PlaylistCard(playlist: PlaylistItem, on_open: EventHandler<String>) -> Element {
    let mut nav = use_context::<NavState>();
    let ui_lang = nav.settings.read().ui_language.clone();
    let pid = playlist.id.clone();
    let first_vid = playlist.first_video_id.clone();
    let is_mix = pid.starts_with("RD")
        || playlist
            .video_count_text
            .as_deref()
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("mix"));
    let mut thumb_failed = use_signal(|| false);
    let mut prev_thumb = use_signal(|| playlist.thumbnail.clone());
    if *prev_thumb.peek() != playlist.thumbnail {
        prev_thumb.set(playlist.thumbnail.clone());
        thumb_failed.set(false);
    }
    let thumb_src = playlist
        .thumbnail
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let ch_opt = playlist
        .channel_name
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let type_label = if is_mix {
        "Mix"
    } else {
        crate::i18n::tr(&ui_lang, "Playlist")
    };

    rsx! {
        div {
            class: "video-card",
            onclick: move |_| {
                if is_mix
                    && let Some(vid) = first_vid.as_ref().filter(|v| !v.trim().is_empty())
                {
                    nav.navigate(Route::watch(vid.clone(), Some(pid.clone())));
                } else {
                    on_open.call(pid.clone());
                }
            },
            div { class: "thumb-wrap",
                if let Some(thumb) = thumb_src && !thumb_failed() {
                    img {
                        class: "thumb-img",
                        src: "{thumb}",
                        loading: "lazy",
                        decoding: "async",
                        onerror: move |_| thumb_failed.set(true),
                    }
                } else {
                    div {
                        class: "thumb-img empty-thumb-fallback",
                        "{type_label}"
                    }
                }
                if let Some(cnt) = &playlist.video_count_text {
                    span {
                        class: "badge-duration",
                        style: "display: inline-flex; align-items: center; gap: 4px;",
                        IconPlaylists { size: 14 }
                        span { "{cnt}" }
                    }
                }
            }
            div { class: "card-text",
                div { class: "card-title", title: "{playlist.title}", "{playlist.title}" }
                div { class: "card-sub",
                    if let Some(ch) = ch_opt {
                        span { "{ch}" }
                        span { {format!("· {type_label}")} }
                    } else {
                        span { "{type_label}" }
                    }
                }
            }
        }
    }
}

fn adjust_post_like_text(current: &Option<String>, delta: i64) -> Option<String> {
    let cur = current.as_deref().map(str::trim).unwrap_or("");
    if cur.is_empty() {
        return if delta > 0 {
            Some("1".into())
        } else {
            None
        };
    }
    if let Ok(n) = cur.parse::<i64>() {
        let next = (n + delta).max(0);
        return if next == 0 {
            None
        } else {
            Some(next.to_string())
        };
    }
    current.clone()
}

#[component]
pub fn PostCard(post: PostItem, on_channel: EventHandler<String>) -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();
    let ui_lang = nav.settings.read().ui_language.clone();

    let mut track_id = use_signal(|| post.id.clone());
    let mut poll_choices = use_signal(|| post.poll_choices.clone());
    let mut is_liked = use_signal(|| post.is_liked);
    let mut likes_text = use_signal(|| post.likes_text.clone());
    let mut comments_open = use_signal(|| false);
    let mut post_err = use_signal(|| None::<String>);

    if *track_id.peek() != post.id {
        track_id.set(post.id.clone());
        poll_choices.set(post.poll_choices.clone());
        is_liked.set(post.is_liked);
        likes_text.set(post.likes_text.clone());
        comments_open.set(false);
        post_err.set(None);
    }

    let mut avatar_failed = use_signal(|| false);
    let mut prev_avatar = use_signal(|| post.author_avatar.clone());
    if *prev_avatar.peek() != post.author_avatar {
        prev_avatar.set(post.author_avatar.clone());
        avatar_failed.set(false);
    }
    let author_initial = initial_for(&post.author);
    let author_cid = post.author_id.clone();
    let avatar_src = post
        .author_avatar
        .as_deref()
        .filter(|s| !s.trim().is_empty());

    let cur_choices: Vec<PostPollChoice> = poll_choices.read().clone();
    let any_voted = cur_choices.iter().any(|c| c.selected);
    let has_like_action = post.like_token.is_some()
        || post.unlike_token.is_some()
        || post.likes_text.is_some();
    let has_comments_btn = post.comments_token.is_some() || post.comments_text.is_some();

    rsx! {
        article { class: "post-card",
            div { class: "row-gap",
                if let Some(av) = avatar_src && !avatar_failed() {
                    img {
                        class: "avatar-sm",
                        src: "{av}",
                        loading: "lazy",
                        decoding: "async",
                        style: if author_cid.is_some() { "cursor: pointer;" } else { "" },
                        onerror: move |_| avatar_failed.set(true),
                        onclick: {
                            let ch = author_cid.clone();
                            move |_| {
                                if let Some(cid) = &ch {
                                    on_channel.call(cid.clone());
                                }
                            }
                        }
                    }
                } else {
                    div {
                        class: "avatar-sm",
                        style: if author_cid.is_some() {
                            "display: inline-flex; align-items: center; justify-content: center; font-size: 0.8125rem; font-weight: 700; color: var(--text-muted); cursor: pointer;"
                        } else {
                            "display: inline-flex; align-items: center; justify-content: center; font-size: 0.8125rem; font-weight: 700; color: var(--text-muted);"
                        },
                        onclick: {
                            let ch = author_cid.clone();
                            move |_| {
                                if let Some(cid) = &ch {
                                    on_channel.call(cid.clone());
                                }
                            }
                        },
                        "{author_initial}"
                    }
                }
                div { style: "min-width: 0; flex: 1;",
                    div { class: "row-gap", style: "gap: 8px;",
                        span {
                            style: if author_cid.is_some() { "font-weight: 700; cursor: pointer;" } else { "font-weight: 700;" },
                            onclick: move |_| {
                                if let Some(cid) = &author_cid {
                                    on_channel.call(cid.clone());
                                }
                            },
                            "{post.author}"
                        }
                        if let Some(pub_t) = &post.published_text {
                            span { class: "card-sub", "{pub_t}" }
                        }
                    }
                }
            }

            if !post.content.trim().is_empty() {
                div { style: "white-space: pre-wrap; word-break: break-word; font-size: 0.875rem;",
                    {crate::ui::pages::render_rich_text_opts(&post.content, use_context::<PlayerState>(), nav, ctx.yt.clone(), false)}
                }
            }

            if !cur_choices.is_empty() {
                div { style: "display: flex; flex-direction: column; gap: 6px;",
                    for (idx, choice) in cur_choices.into_iter().enumerate() {
                        {
                            let pct = choice
                                .vote_ratio
                                .map(|r| (r.clamp(0.0, 1.0) * 100.0).round());
                            let right_txt = choice
                                .votes_text
                                .clone()
                                .or_else(|| pct.filter(|_| any_voted).map(|p| format!("{p:.0}%")));
                            let vote_params = choice.vote_params.clone();
                            let yt = ctx.yt.clone();
                            rsx! {
                                button {
                                    key: "poll-{idx}",
                                    class: if choice.selected { "poll-option-btn selected" } else { "poll-option-btn" },
                                    r#type: "button",
                                    onclick: move |_| {
                                        if !*auth.has_web.peek() {
                                            auth.show_auth_modal.set(true);
                                            return;
                                        }
                                        let Some(params) = vote_params.clone() else {
                                            return;
                                        };
                                        let prev = poll_choices.peek().clone();
                                        let was_sel = prev.get(idx).is_some_and(|c| c.selected);
                                        {
                                            let mut next = poll_choices.write();
                                            for (i, c) in next.iter_mut().enumerate() {
                                                c.selected = if was_sel { false } else { i == idx };
                                            }
                                        }
                                        post_err.set(None);
                                        let yt = yt.clone();
                                        spawn(async move {
                                            if let Err(e) = yt.vote_post_poll(&params).await {
                                                poll_choices.set(prev);
                                                post_err.set(Some(e.to_string()));
                                            }
                                        });
                                    },
                                    if let Some(p) = pct {
                                        div {
                                            class: "poll-bar-fill",
                                            style: "width: {p:.1}%;",
                                        }
                                    }
                                    span { style: "position: relative; z-index: 1;", "{choice.text}" }
                                    if let Some(rt) = right_txt {
                                        span {
                                            style: "position: relative; z-index: 1; font-size: 0.75rem; color: var(--text-muted); flex-shrink: 0;",
                                            "{rt}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(total) = post.poll_total_votes.as_deref().filter(|s| !s.trim().is_empty()) {
                        div { class: "card-sub", style: "font-size: 0.75rem;", "{total}" }
                    }
                }
            } else if !post.poll_options.is_empty() {
                div { style: "display: flex; flex-direction: column; gap: 0.375rem;",
                    for (idx, opt) in post.poll_options.iter().enumerate() {
                        div {
                            key: "poll-txt-{idx}",
                            style: "padding: 0.5rem 0.75rem; border-radius: 0.5rem; background: var(--bg-card); border: 1px solid var(--border); font-size: 0.8125rem;",
                            "{opt}"
                        }
                    }
                    if let Some(total) = post.poll_total_votes.as_deref().filter(|s| !s.trim().is_empty()) {
                        div { class: "card-sub", style: "font-size: 0.75rem;", "{total}" }
                    }
                }
            }

            if !post.images.is_empty() {
                div { style: "display: flex; flex-wrap: wrap; gap: 8px;",
                    for (idx, img_url) in post.images.iter().enumerate() {
                        img {
                            key: "pimg-{idx}",
                            src: "{img_url}",
                            loading: "lazy",
                            decoding: "async",
                            style: "max-width: 100%; max-height: 360px; border-radius: 10px; object-fit: cover;",
                        }
                    }
                }
            }

            if let Some(att_vid) = post.attached_video.clone() {
                {
                    let vid_id = att_vid.id.clone();
                    let is_short = att_vid.is_short;
                    let thumb = att_vid.thumbnail.clone();
                    let title = att_vid.title.clone();
                    let channel_name = att_vid.channel_name.clone();
                    let views = att_vid.views_text.clone();
                    rsx! {
                        div {
                            class: "post-attachment-card",
                            onclick: move |_| {
                                if is_short {
                                    nav.navigate(Route::Shorts { video_id: Some(vid_id.clone()) });
                                } else {
                                    nav.navigate(Route::watch(vid_id.clone(), None));
                                }
                            },
                            if !thumb.trim().is_empty() {
                                img {
                                    src: "{thumb}",
                                    loading: "lazy",
                                    decoding: "async",
                                    style: "width: 120px; height: 68px; object-fit: cover; border-radius: 6px; flex-shrink: 0;",
                                }
                            }
                            div { style: "min-width: 0; flex: 1;",
                                div { style: "font-weight: 600; font-size: 0.84375rem; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;", "{title}" }
                                div { class: "card-sub", style: "margin-top: 2px;",
                                    if !channel_name.trim().is_empty() {
                                        span { "{channel_name}" }
                                    }
                                    if let Some(vw) = views.as_deref().filter(|s| !s.trim().is_empty()) {
                                        if !channel_name.trim().is_empty() {
                                            span { "· {vw}" }
                                        } else {
                                            span { "{vw}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(att_pl) = post.attached_playlist.clone() {
                {
                    let pl_id = att_pl.id.clone();
                    let thumb = att_pl.thumbnail.clone();
                    let title = att_pl.title.clone();
                    let ch_name = att_pl.channel_name.clone();
                    let vc = att_pl.video_count_text.clone();
                    rsx! {
                        div {
                            class: "post-attachment-card",
                            onclick: move |_| {
                                nav.navigate(Route::Playlist {
                                    playlist_id: pl_id.clone(),
                                });
                            },
                            if let Some(th) = thumb.as_deref().filter(|s| !s.trim().is_empty()) {
                                img {
                                    src: "{th}",
                                    loading: "lazy",
                                    decoding: "async",
                                    style: "width: 120px; height: 68px; object-fit: cover; border-radius: 6px; flex-shrink: 0;",
                                }
                            } else {
                                div {
                                    style: "width: 120px; height: 68px; border-radius: 6px; background: var(--bg-card); display: flex; align-items: center; justify-content: center; flex-shrink: 0;",
                                    IconPlaylists { size: 22 }
                                }
                            }
                            div { style: "min-width: 0; flex: 1;",
                                div { style: "font-weight: 600; font-size: 0.84375rem; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;", "{title}" }
                                div { class: "card-sub", style: "margin-top: 2px;",
                                    if let Some(ch) = ch_name.as_deref().filter(|s| !s.trim().is_empty()) {
                                        span { "{ch}" }
                                    }
                                    if let Some(cnt) = vc.as_deref().filter(|s| !s.trim().is_empty()) {
                                        if ch_name.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                                            span { "· {cnt}" }
                                        } else {
                                            span { "{cnt}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if has_like_action || has_comments_btn {
                div { class: "row-gap", style: "gap: 10px; align-items: center;",
                    if has_like_action {
                        button {
                            class: if is_liked() { "btn btn-active" } else { "btn" },
                            r#type: "button",
                            style: "padding: 0.25rem 0.625rem; font-size: 0.78125rem;",
                            onclick: {
                                let yt = ctx.yt.clone();
                                let like_tok = post.like_token.clone();
                                let unlike_tok = post.unlike_token.clone();
                                move |_| {
                                    if !*auth.has_web.peek() {
                                        auth.show_auth_modal.set(true);
                                        return;
                                    }
                                    let prev_liked = *is_liked.peek();
                                    let tok = if prev_liked {
                                        unlike_tok.clone()
                                    } else {
                                        like_tok.clone()
                                    };
                                    let Some(tok) = tok else {
                                        return;
                                    };
                                    let prev_likes = likes_text.peek().clone();
                                    let next_liked = !prev_liked;
                                    let delta = if next_liked { 1 } else { -1 };
                                    is_liked.set(next_liked);
                                    likes_text.set(adjust_post_like_text(&prev_likes, delta));
                                    post_err.set(None);
                                    let yt = yt.clone();
                                    spawn(async move {
                                        if let Err(e) = yt.perform_post_action(&tok).await {
                                            is_liked.set(prev_liked);
                                            likes_text.set(prev_likes);
                                            post_err.set(Some(e.to_string()));
                                        }
                                    });
                                }
                            },
                            IconThumbUp { size: 14 }
                            if let Some(likes) = likes_text() {
                                span { "{likes}" }
                            }
                        }
                    }
                    if has_comments_btn {
                        button {
                            class: if comments_open() { "btn btn-active" } else { "btn" },
                            r#type: "button",
                            style: "padding: 0.25rem 0.625rem; font-size: 0.78125rem;",
                            onclick: move |_| {
                                let cur = *comments_open.peek();
                                comments_open.set(!cur);
                            },
                            IconComment { size: 14 }
                            span { {crate::i18n::tr(&ui_lang, "Comments")} }
                            if let Some(comments) = &post.comments_text {
                                span { "({comments})" }
                            }
                        }
                    }
                }
            }

            if let Some(err) = post_err() {
                div { class: "status-box status-err", style: "padding: 0.375rem 0.625rem; font-size: 0.75rem;", "{err}" }
            }

            if comments_open() {
                div { style: "border-top: 1px solid var(--border); padding-top: 10px;",
                    if post.comments_token.is_some() {
                        super::pages::CommentsSection {
                            key: "post-cmts-{post.id}",
                            video_id: post.id.clone(),
                            comments_token: post.comments_token.clone(),
                            sort_tokens: (None, None),
                            comment_count_text: post.comments_text.clone(),
                            create_comment_params: None,
                            is_post: true,
                        }
                    } else {
                        div { class: "card-sub", {crate::i18n::tr(&ui_lang, "Comments are unavailable for this post.")} }
                    }
                }
            }
        }
    }
}

#[component]
pub fn VideoSkeletonGrid(#[props(default = 8)] count: usize) -> Element {
    rsx! {
        div { class: "video-grid",
            for i in 0..count {
                div { class: "skel-card", key: "skel-{i}",
                    div { class: "skel-thumb" }
                    div { class: "skel-meta",
                        div { class: "skel-avatar" }
                        div { class: "skel-lines",
                            div { class: "skel-line" }
                            div { class: "skel-line skel-line-short" }
                        }
                    }
                }
            }
        }
    }
}
