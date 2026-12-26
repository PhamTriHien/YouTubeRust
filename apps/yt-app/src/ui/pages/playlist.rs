use crate::state::{AppContext, AuthState, NavState, PlayerState, Route};
use crate::ui::cards::VideoCard;
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::collections::HashSet;
use yt_core::{Item, PlaylistItem, PlaylistPage as RemotePlaylist, PlaylistPrivacy, VideoItem};

const MAX_PLAYLIST_ITEMS: usize = 400;

fn format_video_count(n: usize) -> String {
    if n == 1 {
        "1 video".to_string()
    } else {
        format!("{n} videos")
    }
}

fn decrement_video_count_text(
    existing: Option<&str>,
    remaining_loaded: usize,
    has_more: bool,
) -> Option<String> {
    if !has_more {
        return None;
    }
    let raw = existing?.trim();
    let mut digits = String::new();
    let mut started = false;
    for ch in raw.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            started = true;
        } else if started && matches!(ch, ',' | '.' | ' ' | '\u{00a0}') {
            continue;
        } else if started {
            break;
        }
    }
    let parsed = digits.parse::<usize>().ok()?;
    let next = parsed.saturating_sub(1).max(remaining_loaded);
    Some(format_video_count(next))
}

fn clean_playlist_id(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("VL")
        .filter(|rest| !rest.is_empty())
        .unwrap_or(trimmed)
}

#[component]
pub fn PlaylistPage(playlist_id: String) -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();
    let mut player = use_context::<PlayerState>();

    let clean_pid = clean_playlist_id(&playlist_id).to_string();
    let mut prop_pid = use_signal(|| clean_pid.clone());
    if *prop_pid.peek() != clean_pid {
        prop_pid.set(clean_pid.clone());
    }

    let mut title = use_signal(String::new);
    let mut subtitle = use_signal(|| None::<String>);
    let mut playlist_info = use_signal(|| None::<PlaylistItem>);
    let mut remote_editable = use_signal(|| false);
    let mut desc_draft = use_signal(String::new);
    let mut privacy_draft = use_signal(|| None::<PlaylistPrivacy>);
    let mut saving_meta = use_signal(|| false);
    let mut saving_library = use_signal(|| false);
    let mut saving_rename = use_signal(|| false);
    let mut reordering_remote = use_signal(|| false);
    let mut removing_svid = use_signal(|| None::<String>);
    let mut videos = use_signal(Vec::<VideoItem>::new);
    let mut continuation = use_signal(|| None::<String>);
    let mut loading = use_signal(|| true);
    let mut loading_more = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut load_more_error = use_signal(|| None::<String>);
    let mut action_msg = use_signal(|| None::<(bool, String)>);
    let mut load_seq = use_signal(|| 0u64);
    let mut reload_tick = use_signal(|| 0u64);
    let mut inf_epoch = use_signal(|| 0u64);
    let mut inf_triggered = use_signal(|| None::<String>);

    use_drop(|| {
        crate::ui::shell::stop_infinite_observer("yt-inf-playlist");
    });

    let mut renaming = use_signal(|| false);
    let mut rename_draft = use_signal(String::new);
    let mut confirm_delete = use_signal(|| false);
    let mut deleting = use_signal(|| false);

    let ctx_effect = ctx.clone();
    use_effect(move || {
        let pid = prop_pid();
        let _tick = *reload_tick.read();
        let _auth_ver = *auth.version.read();
        let has_web_now = *auth.has_web.read();
        let signed_in_now = *auth.signed_in.read();
        let seq = *load_seq.peek() + 1;
        load_seq.set(seq);
        loading_more.set(false);
        reordering_remote.set(false);
        removing_svid.set(None);
        saving_rename.set(false);
        saving_meta.set(false);
        saving_library.set(false);
        deleting.set(false);
        confirm_delete.set(false);
        renaming.set(false);
        action_msg.set(None);
        error.set(None);
        load_more_error.set(None);
        inf_triggered.set(None);

        if (pid == "WL" && !has_web_now) || (pid == "LL" && !signed_in_now) {
            videos.write().clear();
            continuation.set(None);
            playlist_info.set(None);
            remote_editable.set(false);
            loading.set(false);
            return;
        }

        loading.set(true);
        let yt = ctx_effect.yt.clone();
        spawn(async move {
            match yt.playlist(&pid).await {
                Ok(RemotePlaylist {
                    info,
                    description,
                    privacy,
                    videos: vids,
                    continuation: cont,
                    is_editable,
                }) => {
                    if *load_seq.peek() == seq {
                        let norm_title =
                            if pid == "WL" && info.title.eq_ignore_ascii_case("Watch later") {
                                "Watch Later".to_string()
                            } else {
                                info.title.clone()
                            };
                        title.set(norm_title.clone());
                        rename_draft.set(norm_title);
                        desc_draft.set(description.clone().unwrap_or_default());
                        privacy_draft.set(privacy);
                        subtitle.set(
                            description
                                .filter(|d| !d.trim().is_empty())
                                .or_else(|| info.channel_name.clone()),
                        );
                        let mut loaded = vids;
                        let hit_cap = loaded.len() >= MAX_PLAYLIST_ITEMS;
                        loaded.truncate(MAX_PLAYLIST_ITEMS);
                        playlist_info.set(Some(info));
                        remote_editable.set(is_editable);
                        videos.set(loaded);
                        continuation.set(if hit_cap { None } else { cont });
                        loading.set(false);
                    }
                }
                Err(e) => {
                    if *load_seq.peek() == seq {
                        error.set(Some(e.to_string()));
                        loading.set(false);
                    }
                }
            }
        });
    });

    let run_load_more = {
        let yt = ctx.yt.clone();
        move |token: String| {
            if *loading_more.peek() {
                return;
            }
            let seq = *load_seq.peek();
            loading_more.set(true);
            load_more_error.set(None);
            let yt = yt.clone();
            spawn(async move {
                let res = yt.browse_continue(&token).await;
                if *load_seq.peek() == seq {
                    match res {
                        Ok(page) => {
                            let hit_cap = {
                                let mut existing = videos.write();
                                let mut seen: HashSet<String> = existing
                                    .iter()
                                    .map(|v| v.set_video_id.clone().unwrap_or_else(|| v.id.clone()))
                                    .collect();
                                for it in page.items {
                                    if existing.len() >= MAX_PLAYLIST_ITEMS {
                                        break;
                                    }
                                    if let Item::Video(v) = it {
                                        let key =
                                            v.set_video_id.clone().unwrap_or_else(|| v.id.clone());
                                        if seen.insert(key) {
                                            existing.push(v);
                                        }
                                    }
                                }
                                existing.len() >= MAX_PLAYLIST_ITEMS
                            };
                            continuation.set(if hit_cap { None } else { page.continuation });
                        }
                        Err(e) => load_more_error.set(Some(e.to_string())),
                    }
                    loading_more.set(false);
                }
            });
        }
    };

    let move_remote = {
        let yt = ctx.yt.clone();
        let pid = clean_pid.clone();
        move |svid: String, pred: Option<String>, delta: isize| {
            if *reordering_remote.peek() {
                return;
            }
            let seq = *load_seq.peek();
            reordering_remote.set(true);
            action_msg.set(None);
            let yt = yt.clone();
            let pid = pid.clone();
            spawn(async move {
                let res = yt.playlist_move_video(&pid, &svid, pred.as_deref()).await;
                if *load_seq.peek() != seq {
                    return;
                }
                match res {
                    Ok(()) => {
                        let mut vec = videos.write();
                        if let Some(pos) = vec
                            .iter()
                            .position(|x| x.set_video_id.as_deref() == Some(svid.as_str()))
                            && let Some(dst) = pos.checked_add_signed(delta)
                            && dst < vec.len()
                        {
                            vec.swap(pos, dst);
                        }
                    }
                    Err(e) => {
                        action_msg.set(Some((true, e.to_string())));
                    }
                }
                reordering_remote.set(false);
            });
        }
    };

    let inf_load_more = run_load_more.clone();
    use_effect(move || {
        let pid_inf = prop_pid();
        let enabled = nav.settings.read().infinite_scroll;
        let is_loading = loading();
        let is_loading_more = loading_more();
        let has_err = load_more_error().is_some();
        let cont = continuation();
        let item_count = videos.read().len();
        let has_web_now = *auth.has_web.read();
        let signed_in_now = *auth.signed_in.read();
        let locked = (pid_inf == "WL" && !has_web_now) || (pid_inf == "LL" && !signed_in_now);
        let next_ep = *inf_epoch.peek() + 1;
        inf_epoch.set(next_ep);

        if locked
            || !enabled
            || is_loading
            || is_loading_more
            || has_err
            || item_count >= MAX_PLAYLIST_ITEMS
        {
            crate::ui::shell::stop_infinite_observer("yt-inf-playlist");
            return;
        }
        let Some(token) = cont else {
            crate::ui::shell::stop_infinite_observer("yt-inf-playlist");
            return;
        };
        if inf_triggered.peek().as_deref() == Some(token.as_str()) {
            crate::ui::shell::stop_infinite_observer("yt-inf-playlist");
            return;
        }
        let mut eval = crate::ui::shell::observe_infinite_sentinel("yt-inf-playlist");
        let mut trigger_load = inf_load_more.clone();
        spawn(async move {
            if let Ok(true) = eval.recv::<bool>().await {
                if *inf_epoch.peek() != next_ep
                    || *loading.peek()
                    || *loading_more.peek()
                    || load_more_error.peek().is_some()
                    || continuation.peek().as_deref() != Some(token.as_str())
                    || inf_triggered.peek().as_deref() == Some(token.as_str())
                {
                    return;
                }
                inf_triggered.set(Some(token.clone()));
                trigger_load(token);
            }
        });
    });

    let settings_snap = nav.settings.read().clone();
    let ui_lang = settings_snap.ui_language.clone();
    let list = std::rc::Rc::new(videos.read().clone());
    let signed_in = *auth.signed_in.read();
    let has_web = *auth.has_web.read();
    let wl_locked = clean_pid == "WL" && !has_web;
    let ll_locked = clean_pid == "LL" && !signed_in;
    let can_edit_remote = has_web && remote_editable();
    let can_manage_remote = can_edit_remote && clean_pid != "WL" && clean_pid != "LL";
    let is_saved = signed_in
        && auth
            .cloud_saved_playlists
            .read()
            .iter()
            .any(|p| clean_playlist_id(&p.id) == clean_pid);

    if wl_locked {
        return rsx! {
            div { class: "status-box",
                p { {crate::i18n::tr(&ui_lang, "Watch Later requires Browser or Cookies sign-in")} }
                button {
                    class: "btn btn-primary",
                    style: "margin-top: 0.625rem;",
                    r#type: "button",
                    onclick: move |_| {
                        if signed_in {
                            auth.open_connect_method();
                        } else {
                            auth.open_add_account();
                        }
                    },
                    if signed_in {
                        {crate::i18n::tr(&ui_lang, "Connect another method")}
                    } else {
                        {crate::i18n::tr(&ui_lang, "Sign in")}
                    }
                }
            }
        };
    }

    if ll_locked {
        return rsx! {
            div { class: "status-box",
                p { {crate::i18n::tr(&ui_lang, "Sign in to view Liked Videos")} }
                button {
                    class: "btn btn-primary",
                    style: "margin-top: 0.625rem;",
                    r#type: "button",
                    onclick: move |_| auth.open_add_account(),
                    {crate::i18n::tr(&ui_lang, "Sign in")}
                }
            }
        };
    }

    if let Some(err) = error() {
        return rsx! {
            div { class: "status-box status-err",
                p { "{err}" }
                button {
                    class: "btn",
                    style: "margin-top: 0.625rem;",
                    onclick: move |_| {
                        let n = *reload_tick.peek() + 1;
                        reload_tick.set(n);
                    },
                    {crate::i18n::tr(&ui_lang, "Retry")}
                }
            }
        };
    }
    if loading() {
        return rsx! { crate::ui::cards::VideoSkeletonGrid { count: 8 } };
    }

    let cur_title = title();
    let display_title = if clean_pid == "WL" && cur_title.eq_ignore_ascii_case("Watch later") {
        crate::i18n::tr(&ui_lang, "Watch Later").to_string()
    } else {
        cur_title
    };

    let remote_count_text = playlist_info
        .read()
        .as_ref()
        .and_then(|i| i.video_count_text.clone())
        .filter(|s| !s.trim().is_empty());
    let count_display = match remote_count_text {
        Some(txt) => txt,
        None => format_video_count(list.len()),
    };

    rsx! {
        div { class: "channel-header",
            div {
                h1 { style: "font-size: 1.375rem; font-weight: 700;", "{display_title}" }
                if let Some(sub) = subtitle() {
                    div { class: "card-sub", "{sub}" }
                }
                div { class: "card-sub", "{count_display}" }
            }
            div { class: "row-gap",
                if clean_pid != "WL" && clean_pid != "LL" && !can_manage_remote {
                    button {
                        class: if is_saved { "btn btn-active" } else { "btn" },
                        disabled: saving_library(),
                        onclick: {
                            let yt = ctx.yt.clone();
                            let pid = clean_pid.clone();
                            let ui_lang = ui_lang.clone();
                            move |_| {
                                if !*auth.signed_in.peek() {
                                    auth.open_add_account();
                                    return;
                                }
                                if *saving_library.peek() {
                                    return;
                                }
                                let currently_saved = auth
                                    .cloud_saved_playlists
                                    .peek()
                                    .iter()
                                    .any(|p| clean_playlist_id(&p.id) == pid);
                                saving_library.set(true);
                                action_msg.set(None);
                                let yt = yt.clone();
                                let pid = pid.clone();
                                let ui_lang = ui_lang.clone();
                                spawn(async move {
                                    match yt.playlist_save_to_library(&pid, !currently_saved).await {
                                        Ok(()) => {
                                            let _ = crate::playlist_sync::refresh_cloud_playlists(
                                                &yt,
                                                auth,
                                            )
                                            .await;
                                            let mut nav = nav;
                                            let msg = if currently_saved {
                                                crate::i18n::tr(&ui_lang, "Removed from playlist")
                                            } else {
                                                crate::i18n::tr(&ui_lang, "Saved")
                                            };
                                            nav.show_toast(msg, false);
                                        }
                                        Err(e) => {
                                            action_msg.set(Some((true, e.to_string())));
                                        }
                                    }
                                    saving_library.set(false);
                                });
                            }
                        },
                        if is_saved {
                            IconCheck { size: 15 }
                            span { {crate::i18n::tr(&ui_lang, "Saved")} }
                        } else {
                            IconBookmark { size: 15 }
                            span { {crate::i18n::tr(&ui_lang, "Save playlist")} }
                        }
                    }
                }
                if can_manage_remote {
                    if confirm_delete() {
                        div { class: "confirm-inline",
                            span { style: "font-size: 0.8125rem;", {crate::i18n::tr(&ui_lang, "Delete?")} }
                            button {
                                class: "btn btn-accent",
                                disabled: deleting(),
                                onclick: {
                                    let yt = ctx.yt.clone();
                                    let pid = clean_pid.clone();
                                    move |_| {
                                        if *deleting.peek() {
                                            return;
                                        }
                                        deleting.set(true);
                                        action_msg.set(None);
                                        let yt = yt.clone();
                                        let pid = pid.clone();
                                        spawn(async move {
                                            match yt.playlist_delete(&pid).await {
                                                Ok(()) => {
                                                    let _ = crate::playlist_sync::refresh_cloud_playlists(
                                                        &yt,
                                                        auth,
                                                    )
                                                    .await;
                                                    let mut nav = nav;
                                                    nav.bump_playlists();
                                                    nav.back();
                                                }
                                                Err(e) => {
                                                    action_msg.set(Some((true, e.to_string())));
                                                    deleting.set(false);
                                                    confirm_delete.set(false);
                                                }
                                            }
                                        });
                                    }
                                },
                                {if deleting() { crate::i18n::tr(&ui_lang, "Deleting...") } else { crate::i18n::tr(&ui_lang, "Confirm") }}
                            }
                            button {
                                class: "btn",
                                disabled: deleting(),
                                onclick: move |_| confirm_delete.set(false),
                                {crate::i18n::tr(&ui_lang, "Cancel")}
                            }
                        }
                    } else {
                        button {
                            class: "btn",
                            onclick: move |_| confirm_delete.set(true),
                            IconTrash { size: 15 }
                            span { {crate::i18n::tr(&ui_lang, "Delete")} }
                        }
                    }
                }
                if let Some(first) = list.first() {
                    button {
                        class: "btn btn-primary",
                        onclick: {
                            let first_id = first.id.clone();
                            let list_all = std::rc::Rc::clone(&list);
                            let pl_arg = Some(clean_pid.clone());
                            move |_| {
                                player.set_queue_and_play((*list_all).clone(), 0, pl_arg.clone());
                                nav.navigate(Route::watch(first_id.clone(), pl_arg.clone()));
                            }
                        },
                        IconPlay { size: 16 }
                        span { {crate::i18n::tr(&ui_lang, "Play All")} }
                    }
                    button {
                        class: "btn",
                        onclick: {
                            let list_all = std::rc::Rc::clone(&list);
                            let pl_arg = Some(clean_pid.clone());
                            move |_| {
                                if let Some(first_vid) =
                                    player.start_shuffled_queue((*list_all).clone(), pl_arg.clone())
                                {
                                    nav.navigate(Route::watch(first_vid.id, pl_arg.clone()));
                                }
                            }
                        },
                        IconShuffle { size: 16 }
                        span { {crate::i18n::tr(&ui_lang, "Shuffle")} }
                    }
                    button {
                        class: "btn",
                        onclick: {
                            let list_all = std::rc::Rc::clone(&list);
                            let added_lbl = crate::i18n::tr(&ui_lang, "Added to queue").to_string();
                            move |_| {
                                let count = list_all.len();
                                for v in list_all.iter().cloned() {
                                    player.enqueue_end(v);
                                }
                                nav.show_toast(format!("{added_lbl}: {count}"), false);
                            }
                        },
                        IconQueue { size: 16 }
                        span { {crate::i18n::tr(&ui_lang, "Add to Queue")} }
                    }
                }
            }
        }

        if can_manage_remote {
            if renaming() {
                form {
                    class: "row-gap",
                    style: "margin-bottom: 0.875rem;",
                    onsubmit: {
                        let yt = ctx.yt.clone();
                        let pid = clean_pid.clone();
                        let renamed_msg = crate::i18n::tr(&ui_lang, "Playlist renamed").to_string();
                        move |e| {
                            e.prevent_default();
                            if *saving_rename.peek() {
                                return;
                            }
                            let new_name = rename_draft().trim().to_string();
                            if new_name.is_empty() {
                                return;
                            }
                            let seq = *load_seq.peek();
                            saving_rename.set(true);
                            action_msg.set(None);
                            let yt = yt.clone();
                            let pid = pid.clone();
                            let msg = renamed_msg.clone();
                            spawn(async move {
                                let res = yt.playlist_rename(&pid, &new_name).await;
                                if *load_seq.peek() != seq {
                                    return;
                                }
                                match res {
                                    Ok(()) => {
                                        title.set(new_name.clone());
                                        rename_draft.set(new_name);
                                        renaming.set(false);
                                        let _ = crate::playlist_sync::refresh_cloud_playlists(
                                            &yt,
                                            auth,
                                        )
                                        .await;
                                        let mut nav = nav;
                                        nav.bump_playlists();
                                        nav.show_toast(msg, false);
                                    }
                                    Err(e) => {
                                        action_msg.set(Some((true, e.to_string())));
                                    }
                                }
                                saving_rename.set(false);
                            });
                        }
                    },
                    input {
                        class: "text-input",
                        value: "{rename_draft()}",
                        oninput: move |e| rename_draft.set(e.value()),
                    }
                    button {
                        class: "btn btn-primary",
                        r#type: "submit",
                        disabled: saving_rename(),
                        {crate::i18n::tr(&ui_lang, "Save")}
                    }
                    button {
                        class: "btn",
                        r#type: "button",
                        disabled: saving_rename(),
                        onclick: move |_| renaming.set(false),
                        {crate::i18n::tr(&ui_lang, "Cancel")}
                    }
                }
            } else {
                div { style: "margin-bottom: 0.875rem;",
                    button {
                        class: "btn",
                        onclick: move |_| {
                            rename_draft.set(title());
                            renaming.set(true);
                        },
                        IconEdit { size: 15 }
                        span { {crate::i18n::tr(&ui_lang, "Rename")} }
                    }
                }
            }

            form {
                class: "row-gap",
                style: "margin-bottom: 0.875rem; flex-wrap: wrap; align-items: center;",
                onsubmit: {
                    let yt = ctx.yt.clone();
                    let pid = clean_pid.clone();
                    let meta_msg = crate::i18n::tr(&ui_lang, "Metadata saved").to_string();
                    move |e| {
                        e.prevent_default();
                        if *saving_meta.peek() {
                            return;
                        }
                        let seq = *load_seq.peek();
                        saving_meta.set(true);
                        action_msg.set(None);
                        let yt = yt.clone();
                        let pid = pid.clone();
                        let desc = desc_draft();
                        let priv_val = *privacy_draft.peek();
                        let meta_msg = meta_msg.clone();
                        spawn(async move {
                            let res = yt.playlist_update_meta(&pid, Some(&desc), priv_val).await;
                            if *load_seq.peek() != seq {
                                return;
                            }
                            match res {
                                Ok(()) => {
                                    let next_sub = if desc.trim().is_empty() {
                                        playlist_info.peek().as_ref().and_then(|i| i.channel_name.clone())
                                    } else {
                                        Some(desc)
                                    };
                                    subtitle.set(next_sub);
                                    let mut nav = nav;
                                    nav.show_toast(meta_msg, false);
                                }
                                Err(e) => {
                                    action_msg.set(Some((true, e.to_string())));
                                }
                            }
                            saving_meta.set(false);
                        });
                    }
                },
                label { style: "font-size: 0.8125rem; color: var(--text-muted);",
                    {crate::i18n::tr(&ui_lang, "Privacy")}
                }
                select {
                    class: "select-ctrl",
                    value: match privacy_draft() {
                        None => "",
                        Some(PlaylistPrivacy::Public) => "public",
                        Some(PlaylistPrivacy::Unlisted) => "unlisted",
                        Some(PlaylistPrivacy::Private) => "private",
                    },
                    onchange: move |e| {
                        let p = match e.value().as_str() {
                            "public" => Some(PlaylistPrivacy::Public),
                            "unlisted" => Some(PlaylistPrivacy::Unlisted),
                            "private" => Some(PlaylistPrivacy::Private),
                            _ => None,
                        };
                        privacy_draft.set(p);
                    },
                    option {
                        value: "",
                        selected: privacy_draft().is_none(),
                        {crate::i18n::tr(&ui_lang, "Keep existing")}
                    }
                    option {
                        value: "public",
                        selected: privacy_draft() == Some(PlaylistPrivacy::Public),
                        {crate::i18n::tr(&ui_lang, "Public")}
                    }
                    option {
                        value: "unlisted",
                        selected: privacy_draft() == Some(PlaylistPrivacy::Unlisted),
                        {crate::i18n::tr(&ui_lang, "Unlisted")}
                    }
                    option {
                        value: "private",
                        selected: privacy_draft() == Some(PlaylistPrivacy::Private),
                        {crate::i18n::tr(&ui_lang, "Private")}
                    }
                }
                input {
                    class: "text-input",
                    style: "min-width: 13.75rem; flex: 1;",
                    placeholder: crate::i18n::tr(&ui_lang, "Edit description"),
                    value: "{desc_draft()}",
                    oninput: move |e| desc_draft.set(e.value()),
                }
                button {
                    class: "btn",
                    r#type: "submit",
                    disabled: saving_meta(),
                    IconCheck { size: 15 }
                    span { {crate::i18n::tr(&ui_lang, "Save metadata")} }
                }
            }
        }

        if let Some((is_err, msg)) = action_msg() {
            div {
                class: if is_err { "status-box status-err status-box-compact" } else { "status-box status-box-compact" },
                style: "margin-bottom: 0.75rem;",
                "{msg}"
            }
        }

        if list.is_empty() {
            div { class: "status-box", {crate::i18n::tr(&ui_lang, "No videos in this playlist.")} }
        } else {
            div { class: "video-grid",
                for (vidx, v) in list.iter().cloned().enumerate() {
                    {
                        let vid_id = v.id.clone();
                        let set_vid = v.set_video_id.clone();
                        let pl_arg = Some(clean_pid.clone());
                        let list_for_click = std::rc::Rc::clone(&list);
                        let list_len = list.len();
                        rsx! {
                            div { key: "{vid_id}-{vidx}",
                                VideoCard {
                                    video: v,
                                    on_open: move |vid: VideoItem| {
                                        player.set_queue_and_play((*list_for_click).clone(), vidx, pl_arg.clone());
                                        nav.navigate(Route::watch(vid.id, pl_arg.clone()));
                                    },
                                    on_channel: move |cid: String| nav.navigate(Route::Channel { channel_id: cid }),
                                }
                                if can_edit_remote && let Some(svid) = set_vid {
                                    div { class: "row-gap", style: "margin-top: 0.375rem; gap: 0.375rem;",
                                        if can_manage_remote {
                                            {
                                                let pred_up = if vidx >= 2 {
                                                    list.get(vidx - 2).and_then(|x| x.set_video_id.clone())
                                                } else {
                                                    None
                                                };
                                                let can_move_up = vidx > 0 && (vidx == 1 || pred_up.is_some());
                                                let pred_down = list.get(vidx + 1).and_then(|x| x.set_video_id.clone());
                                                let can_move_down = vidx + 1 < list_len && pred_down.is_some();
                                                let mut move_up_fn = move_remote.clone();
                                                let mut move_down_fn = move_remote.clone();
                                                let svid_up = svid.clone();
                                                let svid_down = svid.clone();
                                                rsx! {
                                                    button {
                                                        class: "btn",
                                                        style: "padding: 0.25rem 0.625rem; font-size: 0.75rem;",
                                                        title: crate::i18n::tr(&ui_lang, "Move up"),
                                                        aria_label: crate::i18n::tr(&ui_lang, "Move up"),
                                                        disabled: !can_move_up || reordering_remote(),
                                                        onclick: move |_| move_up_fn(
                                                            svid_up.clone(),
                                                            pred_up.clone(),
                                                            -1,
                                                        ),
                                                        IconChevronUp { size: 15 }
                                                    }
                                                    button {
                                                        class: "btn",
                                                        style: "padding: 0.25rem 0.625rem; font-size: 0.75rem;",
                                                        title: crate::i18n::tr(&ui_lang, "Move down"),
                                                        aria_label: crate::i18n::tr(&ui_lang, "Move down"),
                                                        disabled: !can_move_down || reordering_remote(),
                                                        onclick: move |_| move_down_fn(
                                                            svid_down.clone(),
                                                            pred_down.clone(),
                                                            1,
                                                        ),
                                                        IconChevronDown { size: 15 }
                                                    }
                                                }
                                            }
                                        }
                                        button {
                                            class: "btn",
                                            style: "padding: 0.25rem 0.625rem; font-size: 0.75rem;",
                                            disabled: removing_svid().as_deref() == Some(svid.as_str()),
                                            onclick: {
                                                let yt = ctx.yt.clone();
                                                let pid = clean_pid.clone();
                                                let rm_msg = crate::i18n::tr(&ui_lang, "Removed from playlist").to_string();
                                                move |_| {
                                                    if removing_svid.peek().as_deref() == Some(svid.as_str()) {
                                                        return;
                                                    }
                                                    let seq = *load_seq.peek();
                                                    let yt = yt.clone();
                                                    let pid = pid.clone();
                                                    let svid = svid.clone();
                                                    let rm_msg = rm_msg.clone();
                                                    removing_svid.set(Some(svid.clone()));
                                                    action_msg.set(None);
                                                    spawn(async move {
                                                        let res = yt.playlist_remove_videos(&pid, &[&svid]).await;
                                                        if *load_seq.peek() != seq {
                                                            return;
                                                        }
                                                        match res {
                                                            Ok(()) => {
                                                                let remaining = {
                                                                    let mut vec = videos.write();
                                                                    vec.retain(|x| {
                                                                        x.set_video_id.as_deref() != Some(svid.as_str())
                                                                    });
                                                                    vec.len()
                                                                };
                                                                let has_more = continuation.peek().is_some();
                                                                if let Some(info) = playlist_info.write().as_mut() {
                                                                    info.video_count_text = decrement_video_count_text(
                                                                        info.video_count_text.as_deref(),
                                                                        remaining,
                                                                        has_more,
                                                                    );
                                                                }
                                                                let mut nav = nav;
                                                                nav.show_toast(rm_msg, false);
                                                            }
                                                            Err(e) => {
                                                                action_msg.set(Some((true, e.to_string())));
                                                            }
                                                        }
                                                        if removing_svid.peek().as_deref() == Some(svid.as_str()) {
                                                            removing_svid.set(None);
                                                        }
                                                    });
                                                }
                                            },
                                            IconTrash { size: 14 }
                                            span { {crate::i18n::tr(&ui_lang, "Delete")} }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(err) = load_more_error() {
                div { class: "status-box status-err", "{err}" }
            }

            if let Some(tok) = continuation() {
                if settings_snap.infinite_scroll
                    && !loading()
                    && !loading_more()
                    && load_more_error().is_none()
                    && list.len() < MAX_PLAYLIST_ITEMS
                {
                    div { id: "yt-inf-playlist", class: "infinite-sentinel" }
                }
                div { class: "center-actions",
                    button {
                        class: "btn",
                        disabled: loading_more(),
                        onclick: {
                            let mut btn_load = run_load_more.clone();
                            move |_| {
                                inf_triggered.set(Some(tok.clone()));
                                btn_load(tok.clone());
                            }
                        },
                        if loading_more() {
                            {crate::i18n::tr(&ui_lang, "Loading...")}
                        } else if load_more_error().is_some() {
                            {crate::i18n::tr(&ui_lang, "Retry")}
                        } else {
                            {crate::i18n::tr(&ui_lang, "Load more")}
                        }
                    }
                }
            }
        }
    }
}
