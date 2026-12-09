use crate::state::{AppContext, AuthState, NavState, PlayerState, Route};
use crate::ui::cards::VideoCard;
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::collections::HashSet;
use yt_core::{Item, PlaylistItem, PlaylistPage as RemotePlaylist, PlaylistPrivacy, VideoItem};

fn format_video_count(n: usize) -> String {
    if n == 1 {
        "1 video".to_string()
    } else {
        format!("{n} videos")
    }
}

fn normalize_playlist_title(name: &str, is_protected: bool) -> String {
    if is_protected && name.eq_ignore_ascii_case("Watch later") {
        "Watch Later".to_string()
    } else {
        name.to_string()
    }
}

fn sync_local_playlist_move(
    yt: yt_core::YtClient,
    yt_pid: String,
    mv_id: String,
    pred_vid: Option<String>,
    mut action_msg: Signal<Option<(bool, String)>>,
) {
    action_msg.set(None);
    spawn(async move {
        match yt.playlist_find_set_video_id(&yt_pid, &mv_id).await {
            Ok(Some(svid)) => {
                let pred_svid = match pred_vid {
                    Some(pvid) => match yt.playlist_find_set_video_id(&yt_pid, &pvid).await {
                        Ok(Some(ps)) => Some(ps),
                        Ok(None) => return,
                        Err(e) => {
                            action_msg.set(Some((true, e.to_string())));
                            return;
                        }
                    },
                    None => None,
                };
                if let Err(e) = yt
                    .playlist_move_video(&yt_pid, &svid, pred_svid.as_deref())
                    .await
                {
                    action_msg.set(Some((true, e.to_string())));
                }
            }
            Ok(None) => {}
            Err(e) => {
                action_msg.set(Some((true, e.to_string())));
            }
        }
    });
}

#[component]
pub fn PlaylistPage(playlist_id: String, is_local: bool) -> Element {
    let ctx = use_context::<AppContext>();
    let auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();
    let mut player = use_context::<PlayerState>();

    let local_id = if is_local {
        playlist_id.parse::<i64>().ok()
    } else {
        None
    };

    let (init_title, init_videos, local_protected, local_yt_id) = if let Some(lid) = local_id {
        let pls = ctx.store.playlists();
        let entry = pls.iter().find(|p| p.id == lid);
        let prot = entry.is_some_and(|p| p.protected);
        let yt_id = entry.and_then(|p| p.yt_id.clone());
        let name = entry
            .map(|p| normalize_playlist_title(&p.name, prot))
            .unwrap_or_else(|| "Playlist".into());
        (name, ctx.store.playlist_items(lid), prot, yt_id)
    } else {
        (String::new(), Vec::new(), false, None)
    };

    let mut title = use_signal(|| init_title);
    let mut subtitle = use_signal(|| None::<String>);
    let mut playlist_info = use_signal(|| None::<PlaylistItem>);
    let mut remote_editable = use_signal(|| false);
    let mut desc_draft = use_signal(String::new);
    let mut privacy_draft = use_signal(|| None::<PlaylistPrivacy>);
    let mut saving_meta = use_signal(|| false);
    let mut reordering_remote = use_signal(|| false);
    let mut videos = use_signal(|| init_videos);
    let mut continuation = use_signal(|| None::<String>);
    let mut loading = use_signal(|| !is_local);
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

    let mut is_saved = use_signal(|| !is_local && ctx.store.is_playlist_saved(&playlist_id));
    let mut synced_yt_id = use_signal(|| local_yt_id);
    let mut syncing_pl = use_signal(|| false);
    let mut local_sync_key = use_signal(|| None::<String>);
    let mut last_pl_ver = use_signal(|| *nav.playlists_ver.peek());
    let mut renaming = use_signal(|| false);
    let mut rename_draft = use_signal(String::new);
    let mut confirm_delete = use_signal(|| false);
    let mut deleting = use_signal(|| false);

    let ctx_effect = ctx.clone();
    let pid_effect = playlist_id.clone();
    use_effect(move || {
        if is_local {
            return;
        }
        let _tick = *reload_tick.read();
        let _auth_ver = *auth.version.read();
        let pid = pid_effect.clone();
        let yt = ctx_effect.yt.clone();
        let seq = *load_seq.peek() + 1;
        load_seq.set(seq);
        loading.set(true);
        loading_more.set(false);
        error.set(None);
        load_more_error.set(None);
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
                        let norm_title = if pid == "WL" && info.title.eq_ignore_ascii_case("Watch later") {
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
                        playlist_info.set(Some(info));
                        remote_editable.set(is_editable);
                        videos.set(vids);
                        continuation.set(cont);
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

    let ctx_local_sync = ctx.clone();
    let mut nav_local_sync = nav;
    use_effect(move || {
        let Some(lid) = local_id else {
            return;
        };
        let pl_ver = *nav.playlists_ver.read();
        if pl_ver != *last_pl_ver.peek() {
            last_pl_ver.set(pl_ver);
            if let Some(entry) = ctx_local_sync
                .store
                .playlists()
                .into_iter()
                .find(|p| p.id == lid)
            {
                let norm = normalize_playlist_title(&entry.name, entry.protected);
                title.set(norm);
                synced_yt_id.set(entry.yt_id);
                videos.set(ctx_local_sync.store.playlist_items(lid));
            }
        }
        let has_web_now = *auth.has_web.read();
        let auth_ver = *auth.version.read();
        if !has_web_now {
            return;
        }
        let Some(yt_pid) = synced_yt_id.peek().clone() else {
            return;
        };
        let sync_key = format!("{lid}:{yt_pid}:{auth_ver}");
        if local_sync_key.peek().as_deref() == Some(sync_key.as_str()) {
            return;
        }
        local_sync_key.set(Some(sync_key));
        let yt = ctx_local_sync.yt.clone();
        let store = ctx_local_sync.store.clone();
        spawn(async move {
            syncing_pl.set(true);
            if crate::playlist_sync::sync_single_local_playlist(
                &yt,
                &store,
                lid,
                PlaylistPrivacy::Private,
            )
            .await
            .is_ok()
            {
                let updated = store.playlist_items(lid);
                let changed = {
                    let cur = videos.peek();
                    updated.len() != cur.len()
                        || updated.iter().zip(cur.iter()).any(|(a, b)| a.id != b.id)
                };
                if changed {
                    videos.set(updated);
                    nav_local_sync.bump_playlists();
                }
            }
            syncing_pl.set(false);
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
                            let mut existing = videos.write();
                            let mut seen: HashSet<String> = existing
                                .iter()
                                .map(|v| {
                                    v.set_video_id
                                        .clone()
                                        .unwrap_or_else(|| v.id.clone())
                                })
                                .collect();
                            for it in page.items {
                                if let Item::Video(v) = it {
                                    let key = v
                                        .set_video_id
                                        .clone()
                                        .unwrap_or_else(|| v.id.clone());
                                    if seen.insert(key) {
                                        existing.push(v);
                                    }
                                }
                            }
                            continuation.set(page.continuation);
                        }
                        Err(e) => load_more_error.set(Some(e.to_string())),
                    }
                    loading_more.set(false);
                }
            });
        }
    };

    let inf_load_more = run_load_more.clone();
    use_effect(move || {
        let enabled = nav.settings.read().infinite_scroll;
        let is_loading = loading();
        let is_loading_more = loading_more();
        let has_err = load_more_error().is_some();
        let cont = continuation();
        let next_ep = *inf_epoch.peek() + 1;
        inf_epoch.set(next_ep);

        if is_local || !enabled || is_loading || is_loading_more || has_err {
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

    let progress_map = ctx.store.progress_map();
    let settings_snap = nav.settings.read().clone();
    let ui_lang = settings_snap.ui_language.clone();
    let list = videos.read().clone();
    let has_web = *auth.has_web.read();
    let can_edit_remote = !is_local && has_web && remote_editable();
    let can_manage_remote = can_edit_remote && playlist_id != "WL" && playlist_id != "LL";
    let can_rename_local = local_id.is_some() && !local_protected;

    if let Some(err) = error() {
        return rsx! {
            div { class: "status-box status-err",
                p { "{err}" }
                button {
                    class: "btn",
                    style: "margin-top: 10px;",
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
        return rsx! { div { class: "status-box", {crate::i18n::tr(&ui_lang, "Loading...")} } };
    }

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
                h1 { style: "font-size: 22px; font-weight: 700;", "{title()}" }
                if let Some(sub) = subtitle() {
                    div { class: "card-sub", "{sub}" }
                }
                div { class: "card-sub", "{count_display}" }
            }
            div { class: "row-gap",
                if !is_local {
                    if playlist_id != "WL" && playlist_id != "LL" {
                        button {
                            class: if is_saved() { "btn btn-active" } else { "btn" },
                            onclick: {
                                let store = ctx.store.clone();
                                let yt = ctx.yt.clone();
                                let pid = playlist_id.clone();
                                let info_opt = playlist_info.read().clone();
                                let cur_title = title();
                                move |_| {
                                    let prev = *is_saved.peek();
                                    let next = !prev;
                                    is_saved.set(next);
                                    action_msg.set(None);
                                    let pl_item = info_opt.clone().unwrap_or_else(|| PlaylistItem {
                                        id: pid.clone(),
                                        title: cur_title.clone(),
                                        ..Default::default()
                                    });
                                    store.save_playlist(&pl_item, next);
                                    if yt.is_signed_in() {
                                        let yt = yt.clone();
                                        let store = store.clone();
                                        let pid = pid.clone();
                                        spawn(async move {
                                            if let Err(e) = yt.playlist_save_to_library(&pid, next).await {
                                                is_saved.set(prev);
                                                store.save_playlist(&pl_item, prev);
                                                action_msg.set(Some((true, e.to_string())));
                                            }
                                        });
                                    }
                                }
                            },
                            if is_saved() {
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
                                span { style: "font-size: 13px;", {crate::i18n::tr(&ui_lang, "Delete?")} }
                                button {
                                    class: "btn btn-accent",
                                    disabled: deleting(),
                                    onclick: {
                                        let yt = ctx.yt.clone();
                                        let store = ctx.store.clone();
                                        let pid = playlist_id.clone();
                                        let info_opt = playlist_info.read().clone();
                                        move |_| {
                                            deleting.set(true);
                                            action_msg.set(None);
                                            let yt = yt.clone();
                                            let store = store.clone();
                                            let pid = pid.clone();
                                            let pl_item = info_opt.clone().unwrap_or_else(|| PlaylistItem {
                                                id: pid.clone(),
                                                ..Default::default()
                                            });
                                            spawn(async move {
                                                match yt.playlist_delete(&pid).await {
                                                    Ok(()) => {
                                                        store.save_playlist(&pl_item, false);
                                                        store.playlist_delete_by_yt_id(&pid);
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
                } else if can_rename_local {
                    if has_web {
                        button {
                            class: if synced_yt_id().is_some() { "btn btn-active" } else { "btn" },
                            disabled: syncing_pl(),
                            title: if synced_yt_id().is_some() {
                                crate::i18n::tr(&ui_lang, "Synced with YouTube")
                            } else {
                                crate::i18n::tr(&ui_lang, "Sync now")
                            },
                            onclick: {
                                let yt = ctx.yt.clone();
                                let store = ctx.store.clone();
                                let lid = local_id.unwrap_or_default();
                                let ok_msg = crate::i18n::tr(&ui_lang, "Playlist synced").to_string();
                                move |_| {
                                    if *syncing_pl.peek() {
                                        return;
                                    }
                                    syncing_pl.set(true);
                                    action_msg.set(None);
                                    let yt = yt.clone();
                                    let store = store.clone();
                                    let ok_msg = ok_msg.clone();
                                    spawn(async move {
                                        match crate::playlist_sync::sync_single_local_playlist(
                                            &yt,
                                            &store,
                                            lid,
                                            PlaylistPrivacy::Private,
                                        )
                                        .await
                                        {
                                            Ok((yt_pid, added)) => {
                                                synced_yt_id.set(Some(yt_pid));
                                                videos.set(store.playlist_items(lid));
                                                let mut nav = nav;
                                                nav.bump_playlists();
                                                let msg = if added > 0 {
                                                    format!("{ok_msg} (+{added})")
                                                } else {
                                                    ok_msg
                                                };
                                                action_msg.set(Some((false, msg)));
                                            }
                                            Err(e) => {
                                                action_msg.set(Some((true, e)));
                                            }
                                        }
                                        syncing_pl.set(false);
                                    });
                                }
                            },
                            if synced_yt_id().is_some() {
                                IconCheck { size: 15 }
                            }
                            span {
                                {if syncing_pl() {
                                    crate::i18n::tr(&ui_lang, "Loading...")
                                } else {
                                    crate::i18n::tr(&ui_lang, "Sync now")
                                }}
                            }
                        }
                    }
                    if confirm_delete() {
                        div { class: "confirm-inline",
                            span { style: "font-size: 13px;", {crate::i18n::tr(&ui_lang, "Delete?")} }
                            button {
                                class: "btn btn-accent",
                                disabled: deleting(),
                                onclick: {
                                    let yt = ctx.yt.clone();
                                    let store = ctx.store.clone();
                                    let lid = local_id.unwrap_or_default();
                                    let yt_id_opt = synced_yt_id.read().clone();
                                    move |_| {
                                        deleting.set(true);
                                        action_msg.set(None);
                                        store.playlist_delete(lid);
                                        let mut nav_cb = nav;
                                        nav_cb.bump_playlists();
                                        if let Some(yt_pid) = yt_id_opt.clone()
                                            && *auth.has_web.peek()
                                        {
                                            let yt = yt.clone();
                                            spawn(async move {
                                                match yt.playlist_delete(&yt_pid).await {
                                                    Ok(()) => nav.back(),
                                                    Err(e) => {
                                                        action_msg.set(Some((true, e.to_string())));
                                                        deleting.set(false);
                                                        confirm_delete.set(false);
                                                    }
                                                }
                                            });
                                        } else {
                                            nav.back();
                                        }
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
                            let list_all = list.clone();
                            let pl_arg = (!is_local).then(|| playlist_id.clone());
                            let cur_title = title();
                            move |_| {
                                if is_local {
                                    player.local_playlist_context.set(Some((cur_title.clone(), list_all.clone())));
                                } else {
                                    player.local_playlist_context.set(None);
                                }
                                player.set_queue_and_play(list_all.clone(), 0, pl_arg.clone());
                                nav.navigate(Route::watch(first_id.clone(), pl_arg.clone()));
                            }
                        },
                        IconPlay { size: 16 }
                        span { {crate::i18n::tr(&ui_lang, "Play All")} }
                    }
                    button {
                        class: "btn",
                        onclick: {
                            let list_all = list.clone();
                            let pl_arg = (!is_local).then(|| playlist_id.clone());
                            let cur_title = title();
                            move |_| {
                                if is_local {
                                    player.local_playlist_context.set(Some((cur_title.clone(), list_all.clone())));
                                } else {
                                    player.local_playlist_context.set(None);
                                }
                                if let Some(first_vid) = player.start_shuffled_queue(list_all.clone(), pl_arg.clone()) {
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
                            let list_all = list.clone();
                            let added_lbl = crate::i18n::tr(&ui_lang, "Added to queue").to_string();
                            move |_| {
                                let count = list_all.len();
                                for v in list_all.iter().cloned() {
                                    player.enqueue_end(v);
                                }
                                action_msg.set(Some((
                                    false,
                                    format!("{added_lbl}: {count}"),
                                )));
                            }
                        },
                        IconQueue { size: 16 }
                        span { {crate::i18n::tr(&ui_lang, "Add to Queue")} }
                    }
                }
            }
        }

        if can_manage_remote || can_rename_local {
            if renaming() {
                form {
                    class: "row-gap",
                    style: "margin-bottom: 14px;",
                    onsubmit: {
                        let yt = ctx.yt.clone();
                        let store = ctx.store.clone();
                        let pid = playlist_id.clone();
                        let yt_id_opt = synced_yt_id.read().clone();
                        let renamed_msg = crate::i18n::tr(&ui_lang, "Playlist renamed").to_string();
                        move |e| {
                            e.prevent_default();
                            let new_name = rename_draft().trim().to_string();
                            if new_name.is_empty() {
                                return;
                            }
                            action_msg.set(None);
                            if let Some(lid) = local_id {
                                store.playlist_rename(lid, &new_name);
                                let mut nav_cb = nav;
                                nav_cb.bump_playlists();
                                title.set(new_name.clone());
                                renaming.set(false);
                                if let Some(yt_pid) = yt_id_opt.clone()
                                    && *auth.has_web.peek()
                                {
                                    let yt = yt.clone();
                                    let msg = renamed_msg.clone();
                                    spawn(async move {
                                        match yt.playlist_rename(&yt_pid, &new_name).await {
                                            Ok(()) => action_msg.set(Some((false, msg))),
                                            Err(e) => action_msg.set(Some((true, e.to_string()))),
                                        }
                                    });
                                } else {
                                    action_msg.set(Some((false, renamed_msg.clone())));
                                }
                                return;
                            }
                            let yt = yt.clone();
                            let store = store.clone();
                            let pid = pid.clone();
                            let msg = renamed_msg.clone();
                            spawn(async move {
                                match yt.playlist_rename(&pid, &new_name).await {
                                    Ok(()) => {
                                        if let Some(lid) = store.playlist_by_yt_id(&pid) {
                                            store.playlist_rename(lid, &new_name);
                                            let mut nav = nav;
                                            nav.bump_playlists();
                                        }
                                        title.set(new_name);
                                        renaming.set(false);
                                        action_msg.set(Some((false, msg)));
                                    }
                                    Err(e) => {
                                        action_msg.set(Some((true, e.to_string())));
                                    }
                                }
                            });
                        }
                    },
                    input {
                        class: "text-input",
                        value: "{rename_draft()}",
                        oninput: move |e| rename_draft.set(e.value()),
                    }
                    button { class: "btn btn-primary", r#type: "submit", {crate::i18n::tr(&ui_lang, "Save")} }
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: move |_| renaming.set(false),
                        {crate::i18n::tr(&ui_lang, "Cancel")}
                    }
                }
            } else {
                div { style: "margin-bottom: 14px;",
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
        }

        if can_manage_remote {
            form {
                class: "row-gap",
                style: "margin-bottom: 14px; flex-wrap: wrap; align-items: center;",
                onsubmit: {
                    let yt = ctx.yt.clone();
                    let pid = playlist_id.clone();
                    let meta_msg = crate::i18n::tr(&ui_lang, "Metadata saved").to_string();
                    move |e| {
                        e.prevent_default();
                        if *saving_meta.peek() {
                            return;
                        }
                        saving_meta.set(true);
                        action_msg.set(None);
                        let yt = yt.clone();
                        let pid = pid.clone();
                        let desc = desc_draft();
                        let priv_val = *privacy_draft.peek();
                        let meta_msg = meta_msg.clone();
                        spawn(async move {
                            match yt.playlist_update_meta(&pid, Some(&desc), priv_val).await {
                                Ok(()) => {
                                    let next_sub = if desc.trim().is_empty() {
                                        playlist_info.peek().as_ref().and_then(|i| i.channel_name.clone())
                                    } else {
                                        Some(desc)
                                    };
                                    subtitle.set(next_sub);
                                    action_msg.set(Some((false, meta_msg)));
                                }
                                Err(e) => {
                                    action_msg.set(Some((true, e.to_string())));
                                }
                            }
                            saving_meta.set(false);
                        });
                    }
                },
                label { style: "font-size: 13px; color: var(--text-muted);",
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
                    style: "min-width: 220px; flex: 1;",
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
                class: if is_err { "status-box status-err" } else { "status-box" },
                style: "padding: 8px 12px; margin-bottom: 12px;",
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
                        let prog = progress_map.get(&vid_id).copied();
                        let pl_arg = (!is_local).then(|| playlist_id.clone());
                        let list_for_click = list.clone();
                        let list_len = list.len();
                        let cur_title = title();
                        rsx! {
                            div { key: "{vid_id}-{vidx}",
                                VideoCard {
                                    video: v,
                                    progress: prog,
                                    on_open: move |vid: VideoItem| {
                                        if is_local {
                                            player.local_playlist_context.set(Some((cur_title.clone(), list_for_click.clone())));
                                        } else {
                                            player.local_playlist_context.set(None);
                                        }
                                        player.set_queue_and_play(list_for_click.clone(), vidx, pl_arg.clone());
                                        nav.navigate(Route::watch(vid.id, pl_arg.clone()));
                                    },
                                    on_channel: move |cid: String| nav.navigate(Route::Channel { channel_id: cid }),
                                }
                                if let Some(lid) = local_id {
                                    div { class: "row-gap", style: "margin-top: 6px; gap: 6px;",
                                        button {
                                            class: "btn",
                                            style: "padding: 4px 10px; font-size: 12px;",
                                            title: crate::i18n::tr(&ui_lang, "Move up"),
                                            aria_label: crate::i18n::tr(&ui_lang, "Move up"),
                                            disabled: vidx == 0,
                                            onclick: {
                                                let store = ctx.store.clone();
                                                let yt = ctx.yt.clone();
                                                let mv_id = vid_id.clone();
                                                let yt_id_opt = synced_yt_id.read().clone();
                                                move |_| {
                                                    store.playlist_move(lid, &mv_id, -1);
                                                    let new_list = store.playlist_items(lid);
                                                    let new_idx = new_list.iter().position(|x| x.id == mv_id);
                                                    videos.set(new_list.clone());
                                                    let mut nav_cb = nav;
                                                    nav_cb.bump_playlists();
                                                    if let Some(yt_pid) = yt_id_opt.clone()
                                                        && *auth.has_web.peek()
                                                        && let Some(idx) = new_idx
                                                    {
                                                        let pred_vid = (idx > 0).then(|| new_list[idx - 1].id.clone());
                                                        sync_local_playlist_move(
                                                            yt.clone(),
                                                            yt_pid,
                                                            mv_id.clone(),
                                                            pred_vid,
                                                            action_msg,
                                                        );
                                                    }
                                                }
                                            },
                                            IconChevronUp { size: 15 }
                                        }
                                        button {
                                            class: "btn",
                                            style: "padding: 4px 10px; font-size: 12px;",
                                            title: crate::i18n::tr(&ui_lang, "Move down"),
                                            aria_label: crate::i18n::tr(&ui_lang, "Move down"),
                                            disabled: vidx + 1 >= list_len,
                                            onclick: {
                                                let store = ctx.store.clone();
                                                let yt = ctx.yt.clone();
                                                let mv_id = vid_id.clone();
                                                let yt_id_opt = synced_yt_id.read().clone();
                                                move |_| {
                                                    store.playlist_move(lid, &mv_id, 1);
                                                    let new_list = store.playlist_items(lid);
                                                    let new_idx = new_list.iter().position(|x| x.id == mv_id);
                                                    videos.set(new_list.clone());
                                                    let mut nav_cb = nav;
                                                    nav_cb.bump_playlists();
                                                    if let Some(yt_pid) = yt_id_opt.clone()
                                                        && *auth.has_web.peek()
                                                        && let Some(idx) = new_idx
                                                    {
                                                        let pred_vid = (idx > 0).then(|| new_list[idx - 1].id.clone());
                                                        sync_local_playlist_move(
                                                            yt.clone(),
                                                            yt_pid,
                                                            mv_id.clone(),
                                                            pred_vid,
                                                            action_msg,
                                                        );
                                                    }
                                                }
                                            },
                                            IconChevronDown { size: 15 }
                                        }
                                        button {
                                            class: "btn",
                                            style: "padding: 4px 10px; font-size: 12px;",
                                            onclick: {
                                                let store = ctx.store.clone();
                                                let yt = ctx.yt.clone();
                                                let rm_id = vid_id.clone();
                                                let yt_id_opt = synced_yt_id.read().clone();
                                                move |_| {
                                                    store.playlist_remove(lid, &rm_id);
                                                    videos.set(store.playlist_items(lid));
                                                    let mut nav_cb = nav;
                                                    nav_cb.bump_playlists();
                                                    if let Some(yt_pid) = yt_id_opt.clone()
                                                        && *auth.has_web.peek()
                                                    {
                                                        let yt = yt.clone();
                                                        let rm = rm_id.clone();
                                                        action_msg.set(None);
                                                        spawn(async move {
                                                            match yt.playlist_find_set_video_id(&yt_pid, &rm).await {
                                                                Ok(Some(svid)) => {
                                                                    if let Err(e) = yt.playlist_remove_videos(&yt_pid, &[svid.as_str()]).await {
                                                                        action_msg.set(Some((true, e.to_string())));
                                                                    }
                                                                }
                                                                Ok(None) => {}
                                                                Err(e) => {
                                                                    action_msg.set(Some((true, e.to_string())));
                                                                }
                                                            }
                                                        });
                                                    }
                                                }
                                            },
                                            IconTrash { size: 14 }
                                            span { {crate::i18n::tr(&ui_lang, "Delete")} }
                                        }
                                    }
                                } else if can_edit_remote && let Some(svid) = set_vid {
                                    div { class: "row-gap", style: "margin-top: 6px; gap: 6px;",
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
                                                let yt_up = ctx.yt.clone();
                                                let store_up = ctx.store.clone();
                                                let yt_down = ctx.yt.clone();
                                                let store_down = ctx.store.clone();
                                                let pid_up = playlist_id.clone();
                                                let pid_down = playlist_id.clone();
                                                let svid_up = svid.clone();
                                                let svid_down = svid.clone();
                                                rsx! {
                                                    button {
                                                        class: "btn",
                                                        style: "padding: 4px 10px; font-size: 12px;",
                                                        title: crate::i18n::tr(&ui_lang, "Move up"),
                                                        aria_label: crate::i18n::tr(&ui_lang, "Move up"),
                                                        disabled: !can_move_up || reordering_remote(),
                                                        onclick: move |_| {
                                                            if *reordering_remote.peek() {
                                                                return;
                                                            }
                                                            reordering_remote.set(true);
                                                            action_msg.set(None);
                                                            let yt = yt_up.clone();
                                                            let store = store_up.clone();
                                                            let pid = pid_up.clone();
                                                            let sv = svid_up.clone();
                                                            let pred = pred_up.clone();
                                                            spawn(async move {
                                                                match yt.playlist_move_video(&pid, &sv, pred.as_deref()).await {
                                                                    Ok(()) => {
                                                                        let snapshot = {
                                                                            let mut vec = videos.write();
                                                                            if let Some(pos) = vec
                                                                                .iter()
                                                                                .position(|x| x.set_video_id.as_deref() == Some(sv.as_str()))
                                                                                && pos > 0
                                                                            {
                                                                                vec.swap(pos, pos - 1);
                                                                            }
                                                                            vec.clone()
                                                                        };
                                                                        if let Some(lid) = store.playlist_by_yt_id(&pid) {
                                                                            store.playlist_sync_items(lid, &snapshot);
                                                                            let mut nav = nav;
                                                                            nav.bump_playlists();
                                                                        }
                                                                    }
                                                                    Err(e) => {
                                                                        action_msg.set(Some((true, e.to_string())));
                                                                    }
                                                                }
                                                                reordering_remote.set(false);
                                                            });
                                                        },
                                                        IconChevronUp { size: 15 }
                                                    }
                                                    button {
                                                        class: "btn",
                                                        style: "padding: 4px 10px; font-size: 12px;",
                                                        title: crate::i18n::tr(&ui_lang, "Move down"),
                                                        aria_label: crate::i18n::tr(&ui_lang, "Move down"),
                                                        disabled: !can_move_down || reordering_remote(),
                                                        onclick: move |_| {
                                                            if *reordering_remote.peek() {
                                                                return;
                                                            }
                                                            reordering_remote.set(true);
                                                            action_msg.set(None);
                                                            let yt = yt_down.clone();
                                                            let store = store_down.clone();
                                                            let pid = pid_down.clone();
                                                            let sv = svid_down.clone();
                                                            let pred = pred_down.clone();
                                                            spawn(async move {
                                                                match yt.playlist_move_video(&pid, &sv, pred.as_deref()).await {
                                                                    Ok(()) => {
                                                                        let snapshot = {
                                                                            let mut vec = videos.write();
                                                                            if let Some(pos) = vec
                                                                                .iter()
                                                                                .position(|x| x.set_video_id.as_deref() == Some(sv.as_str()))
                                                                                && pos + 1 < vec.len()
                                                                            {
                                                                                vec.swap(pos, pos + 1);
                                                                            }
                                                                            vec.clone()
                                                                        };
                                                                        if let Some(lid) = store.playlist_by_yt_id(&pid) {
                                                                            store.playlist_sync_items(lid, &snapshot);
                                                                            let mut nav = nav;
                                                                            nav.bump_playlists();
                                                                        }
                                                                    }
                                                                    Err(e) => {
                                                                        action_msg.set(Some((true, e.to_string())));
                                                                    }
                                                                }
                                                                reordering_remote.set(false);
                                                            });
                                                        },
                                                        IconChevronDown { size: 15 }
                                                    }
                                                }
                                            }
                                        }
                                        button {
                                            class: "btn",
                                            style: "padding: 4px 10px; font-size: 12px;",
                                            onclick: {
                                                let yt = ctx.yt.clone();
                                                let store = ctx.store.clone();
                                                let pid = playlist_id.clone();
                                                move |_| {
                                                    let yt = yt.clone();
                                                    let store = store.clone();
                                                    let pid = pid.clone();
                                                    let svid = svid.clone();
                                                    action_msg.set(None);
                                                    spawn(async move {
                                                        match yt.playlist_remove_videos(&pid, &[&svid]).await {
                                                            Ok(()) => {
                                                                let snapshot = {
                                                                    let mut vec = videos.write();
                                                                    vec.retain(|x| x.set_video_id.as_deref() != Some(svid.as_str()));
                                                                    vec.clone()
                                                                };
                                                                if let Some(lid) = store.playlist_by_yt_id(&pid) {
                                                                    store.playlist_sync_items(lid, &snapshot);
                                                                    let mut nav = nav;
                                                                    nav.bump_playlists();
                                                                }
                                                            }
                                                            Err(e) => {
                                                                action_msg.set(Some((true, e.to_string())));
                                                            }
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
                if !is_local && settings_snap.infinite_scroll && !loading() && !loading_more() && load_more_error().is_none() {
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
