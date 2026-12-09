use crate::state::{AppContext, AuthState, NavState, Route};
use crate::ui::cards::{PlaylistCard, VideoCard};
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::collections::HashSet;
use yt_core::{Item, PlaylistItem, PlaylistPrivacy, VideoItem};

fn normalize_tab(raw: &str) -> &'static str {
    match raw {
        "playlists" => "playlists",
        "saved" => "saved",
        _ => "history",
    }
}

fn format_video_count(n: usize) -> String {
    if n == 1 {
        "1 video".to_string()
    } else {
        format!("{n} videos")
    }
}

fn display_local_playlist_name(name: &str, protected: bool) -> String {
    if protected && name.eq_ignore_ascii_case("Watch later") {
        "Watch Later".to_string()
    } else {
        name.to_string()
    }
}

#[component]
pub fn LibraryPage(initial_tab: String) -> Element {
    let ctx = use_context::<AppContext>();
    let auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();

    let mut active_tab = use_signal(|| normalize_tab(&initial_tab));
    let mut prev_initial_tab = use_signal(|| initial_tab.clone());
    if *prev_initial_tab.peek() != initial_tab {
        prev_initial_tab.set(initial_tab.clone());
        active_tab.set(normalize_tab(&initial_tab));
    }

    let mut history_source = use_signal(|| "local");
    let mut filter_q = use_signal(String::new);
    let mut history_limit = use_signal(|| 100usize);
    let mut confirm_clear = use_signal(|| false);

    let mut new_playlist_name = use_signal(String::new);
    let mut sync_new_playlist = use_signal(|| *auth.has_web.peek());
    let mut prev_has_web = use_signal(|| *auth.has_web.peek());
    let mut new_pl_privacy = use_signal(|| PlaylistPrivacy::Private);
    let mut creating_pl = use_signal(|| false);
    let mut syncing_playlists = use_signal(|| false);

    let mut confirm_delete_pl = use_signal(|| None::<i64>);
    let mut renaming_local_id = use_signal(|| None::<i64>);
    let mut rename_local_draft = use_signal(String::new);

    let mut refresh_ver = use_signal(|| 0u64);
    let mut status_msg = use_signal(|| None::<(bool, String)>);

    let mut remote_hist_items = use_signal(Vec::<VideoItem>::new);
    let mut remote_hist_cont = use_signal(|| None::<String>);
    let mut remote_hist_loading = use_signal(|| false);
    let mut remote_hist_loading_more = use_signal(|| false);
    let mut remote_hist_err = use_signal(|| None::<String>);
    let mut remote_hist_more_err = use_signal(|| None::<String>);
    let mut remote_hist_reload = use_signal(|| 0u64);
    let mut remote_hist_seq = use_signal(|| 0u64);
    let mut last_hist_key = use_signal(|| None::<(u64, u64)>);
    let mut remote_hist_search_q = use_signal(|| None::<String>);
    let mut confirm_clear_remote = use_signal(|| false);
    let mut clearing_remote = use_signal(|| false);

    let mut syncing_history = use_signal(|| false);

    let mut remote_playlists = use_signal(Vec::<PlaylistItem>::new);
    let mut remote_pl_loading = use_signal(|| false);
    let mut remote_pl_err = use_signal(|| None::<String>);
    let mut remote_pl_reload = use_signal(|| 0u64);
    let mut remote_pl_seq = use_signal(|| 0u64);
    let mut last_pl_key = use_signal(|| None::<(u64, u64)>);
    let mut inf_epoch = use_signal(|| 0u64);
    let mut inf_triggered = use_signal(|| None::<String>);

    use_drop(|| {
        crate::ui::shell::stop_infinite_observer("yt-inf-lib-hist");
    });

    let ctx_hist = ctx.clone();
    use_effect(move || {
        let signed = *auth.signed_in.read();
        let ver = *auth.version.read();
        if !signed && *history_source.peek() == "youtube" {
            history_source.set("local");
        }
        if active_tab() != "history" || history_source() != "youtube" || !signed {
            return;
        }
        let tick = *remote_hist_reload.read();
        let key = (ver, tick);
        if last_hist_key.peek().as_ref() == Some(&key) {
            return;
        }
        last_hist_key.set(Some(key));
        let seq = *remote_hist_seq.peek() + 1;
        remote_hist_seq.set(seq);
        remote_hist_loading.set(true);
        remote_hist_loading_more.set(false);
        remote_hist_err.set(None);
        remote_hist_more_err.set(None);
        inf_triggered.set(None);
        let yt = ctx_hist.yt.clone();
        spawn(async move {
            match yt.remote_history().await {
                Ok(page) => {
                    if *remote_hist_seq.peek() == seq {
                        let vids: Vec<VideoItem> = page
                            .items
                            .into_iter()
                            .filter_map(|it| match it {
                                Item::Video(v) => Some(v),
                                _ => None,
                            })
                            .collect();
                        remote_hist_items.set(vids);
                        remote_hist_cont.set(page.continuation);
                    }
                }
                Err(e) => {
                    if *remote_hist_seq.peek() == seq {
                        remote_hist_err.set(Some(e.to_string()));
                    }
                }
            }
            if *remote_hist_seq.peek() == seq {
                remote_hist_loading.set(false);
            }
        });
    });

    let ctx_pl = ctx.clone();
    let mut nav_pl_fx = nav;
    use_effect(move || {
        let signed = *auth.signed_in.read();
        let ver = *auth.version.read();
        if active_tab() != "playlists" || !signed {
            return;
        }
        let tick = *remote_pl_reload.read();
        let key = (ver, tick);
        if last_pl_key.peek().as_ref() == Some(&key) {
            return;
        }
        last_pl_key.set(Some(key));
        let seq = *remote_pl_seq.peek() + 1;
        remote_pl_seq.set(seq);
        remote_pl_loading.set(true);
        remote_pl_err.set(None);
        let yt = ctx_pl.yt.clone();
        let store = ctx_pl.store.clone();
        spawn(async move {
            match crate::playlist_sync::sync_playlists_with_cloud(
                &yt,
                &store,
                yt.has_web_auth(),
            )
            .await
            {
                Ok(report) => {
                    if *remote_pl_seq.peek() == seq {
                        let combined: Vec<PlaylistItem> = report
                            .snapshot
                            .owned
                            .into_iter()
                            .chain(report.snapshot.saved)
                            .collect();
                        remote_playlists.set(combined);
                        if !report.errors.is_empty() {
                            remote_pl_err.set(Some(report.errors.join("; ")));
                        }
                        nav_pl_fx.bump_playlists();
                    }
                }
                Err(e) => {
                    if *remote_pl_seq.peek() == seq {
                        remote_pl_err.set(Some(e));
                    }
                }
            }
            if *remote_pl_seq.peek() == seq {
                remote_pl_loading.set(false);
            }
        });
    });

    let run_remote_hist_load_more = {
        let yt = ctx.yt.clone();
        move |token: String| {
            if *remote_hist_loading_more.peek() {
                return;
            }
            let seq = *remote_hist_seq.peek();
            remote_hist_loading_more.set(true);
            remote_hist_more_err.set(None);
            let yt = yt.clone();
            spawn(async move {
                let res = yt.authed_browse_continue(&token).await;
                if *remote_hist_seq.peek() == seq {
                    match res {
                        Ok(page) => {
                            let mut existing = remote_hist_items.write();
                            let mut seen: HashSet<String> =
                                existing.iter().map(|v| v.id.clone()).collect();
                            for it in page.items {
                                if let Item::Video(v) = it
                                    && seen.insert(v.id.clone())
                                {
                                    existing.push(v);
                                }
                            }
                            remote_hist_cont.set(page.continuation);
                        }
                        Err(e) => remote_hist_more_err.set(Some(e.to_string())),
                    }
                    remote_hist_loading_more.set(false);
                }
            });
        }
    };

    let inf_load_more = run_remote_hist_load_more.clone();
    use_effect(move || {
        let enabled = nav.settings.read().infinite_scroll;
        let signed = *auth.signed_in.read();
        let tab = active_tab();
        let hsrc = history_source();
        let is_loading = remote_hist_loading();
        let is_loading_more = remote_hist_loading_more();
        let has_err = remote_hist_more_err().is_some();
        let cont = remote_hist_cont();
        let next_ep = *inf_epoch.peek() + 1;
        inf_epoch.set(next_ep);

        if tab != "history"
            || hsrc != "youtube"
            || !signed
            || !enabled
            || is_loading
            || is_loading_more
            || has_err
        {
            crate::ui::shell::stop_infinite_observer("yt-inf-lib-hist");
            return;
        }
        let Some(token) = cont else {
            crate::ui::shell::stop_infinite_observer("yt-inf-lib-hist");
            return;
        };
        if inf_triggered.peek().as_deref() == Some(token.as_str()) {
            crate::ui::shell::stop_infinite_observer("yt-inf-lib-hist");
            return;
        }
        let mut eval = crate::ui::shell::observe_infinite_sentinel("yt-inf-lib-hist");
        let mut trigger_load = inf_load_more.clone();
        spawn(async move {
            if let Ok(true) = eval.recv::<bool>().await {
                if *inf_epoch.peek() != next_ep
                    || *active_tab.peek() != "history"
                    || *history_source.peek() != "youtube"
                    || !*auth.signed_in.peek()
                    || *remote_hist_loading.peek()
                    || *remote_hist_loading_more.peek()
                    || remote_hist_more_err.peek().is_some()
                    || remote_hist_cont.peek().as_deref() != Some(token.as_str())
                    || inf_triggered.peek().as_deref() == Some(token.as_str())
                {
                    return;
                }
                inf_triggered.set(Some(token.clone()));
                trigger_load(token);
            }
        });
    });

    let _ = refresh_ver();
    let _pl_ver = (nav.playlists_ver)();
    let signed_in = *auth.signed_in.read();
    let has_web = *auth.has_web.read();
    if has_web != *prev_has_web.peek() {
        prev_has_web.set(has_web);
        sync_new_playlist.set(has_web);
    }
    let cur_hist_source = if signed_in { history_source() } else { "local" };
    let settings = nav.settings.read().clone();
    let ui_lang = settings.ui_language.clone();

    let cur_limit = history_limit();
    let cur_filter = filter_q();
    let mut history = ctx.store.history_list(&cur_filter, cur_limit + 1);
    let has_more_local_hist = history.len() > cur_limit;
    if has_more_local_hist {
        history.truncate(cur_limit);
    }

    let playlists = ctx.store.playlists();
    let mirrored_yt_ids: HashSet<String> = playlists
        .iter()
        .filter_map(|p| p.yt_id.clone())
        .filter(|id| !id.trim().is_empty())
        .collect();
    let unmirrored_remote: Vec<PlaylistItem> = remote_playlists
        .read()
        .iter()
        .filter(|rpl| !mirrored_yt_ids.contains(&rpl.id))
        .cloned()
        .collect();
    let saved_playlists = ctx.store.saved_playlists();
    let progress_map = ctx.store.progress_map();

    let local_wl_id = playlists
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case("Watch later"))
        .map(|p| p.id.to_string());
    let local_fav_id = playlists
        .iter()
        .find(|p| p.protected && p.name == "Favorites")
        .or_else(|| {
            playlists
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

    let q_lower = cur_filter.trim().to_lowercase();
    let skip_client_filter = remote_hist_search_q()
        .as_deref()
        .is_some_and(|sq| sq == cur_filter.trim());
    let filtered_remote_hist: Vec<VideoItem> = remote_hist_items
        .read()
        .iter()
        .filter(|v| {
            skip_client_filter
                || q_lower.is_empty()
                || v.title.to_lowercase().contains(&q_lower)
                || v.channel_name.to_lowercase().contains(&q_lower)
        })
        .cloned()
        .collect();

    rsx! {
        div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 12px;",
            div { class: "chips-row", style: "margin-bottom: 0;",
                button {
                    class: if active_tab() == "history" { "chip active" } else { "chip" },
                    style: "display: inline-flex; align-items: center; gap: 6px;",
                    onclick: move |_| {
                        active_tab.set("history");
                        status_msg.set(None);
                    },
                    IconHistory { size: 16 }
                    span { {crate::i18n::tr(&ui_lang, "History")} }
                }
                button {
                    class: if active_tab() == "playlists" { "chip active" } else { "chip" },
                    style: "display: inline-flex; align-items: center; gap: 6px;",
                    onclick: move |_| {
                        active_tab.set("playlists");
                        status_msg.set(None);
                    },
                    IconPlaylists { size: 16 }
                    span { {crate::i18n::tr(&ui_lang, "Playlists")} }
                }
                button {
                    class: if active_tab() == "saved" { "chip active" } else { "chip" },
                    style: "display: inline-flex; align-items: center; gap: 6px;",
                    onclick: move |_| {
                        active_tab.set("saved");
                        status_msg.set(None);
                    },
                    IconBookmark { size: 16 }
                    span { {crate::i18n::tr(&ui_lang, "Saved Playlists")} }
                }
            }
            div { class: "row-gap",
                if let Some(wl_id) = wl_target_id {
                    button {
                        class: "btn",
                        onclick: move |_| nav.navigate(Route::Playlist {
                            playlist_id: wl_id.clone(),
                            is_local: wl_is_local,
                        }),
                        IconWatchLater { size: 16 }
                        span { {crate::i18n::tr(&ui_lang, "Watch Later")} }
                    }
                }
                if let Some(liked_id) = liked_target_id {
                    button {
                        class: "btn",
                        onclick: move |_| nav.navigate(Route::Playlist {
                            playlist_id: liked_id.clone(),
                            is_local: liked_is_local,
                        }),
                        IconLiked { size: 16 }
                        span {
                            if signed_in {
                                {crate::i18n::tr(&ui_lang, "Liked Videos")}
                            } else {
                                {crate::i18n::tr(&ui_lang, "Favorites")}
                            }
                        }
                    }
                }
            }
        }

        if let Some((is_err, msg)) = status_msg() {
            div {
                class: if is_err { "status-box status-err" } else { "status-box" },
                style: "padding: 8px 12px; margin-bottom: 12px;",
                "{msg}"
            }
        }

        if active_tab() == "history" {
            if !settings.history_enabled {
                div {
                    class: "status-box",
                    style: "border: 1px solid var(--warn); color: var(--warn); padding: 10px 14px; margin-bottom: 12px;",
                    {crate::i18n::tr(&ui_lang, "Watch history is paused. New videos will not be saved locally.")}
                }
            }

            div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 14px;",
                div { class: "row-gap",
                    if signed_in {
                        button {
                            class: if cur_hist_source == "local" { "chip active" } else { "chip" },
                            onclick: move |_| history_source.set("local"),
                            {crate::i18n::tr(&ui_lang, "Local")}
                        }
                        button {
                            class: if cur_hist_source == "youtube" { "chip active" } else { "chip" },
                            onclick: move |_| {
                                history_source.set("youtube");
                                confirm_clear.set(false);
                            },
                            "YouTube"
                        }
                    }
                    form {
                        class: "row-gap",
                        style: "gap: 4px;",
                        onsubmit: {
                            let yt = ctx.yt.clone();
                            move |e| {
                                e.prevent_default();
                                if cur_hist_source != "youtube" {
                                    return;
                                }
                                let q = filter_q().trim().to_string();
                                if q.is_empty() {
                                    remote_hist_search_q.set(None);
                                    last_hist_key.set(None);
                                    let n = *remote_hist_reload.peek() + 1;
                                    remote_hist_reload.set(n);
                                    return;
                                }
                                let seq = *remote_hist_seq.peek() + 1;
                                remote_hist_seq.set(seq);
                                remote_hist_search_q.set(Some(q.clone()));
                                remote_hist_loading.set(true);
                                remote_hist_loading_more.set(false);
                                remote_hist_err.set(None);
                                remote_hist_more_err.set(None);
                                let yt = yt.clone();
                                spawn(async move {
                                    match yt.remote_history_search(&q).await {
                                        Ok(page) => {
                                            if *remote_hist_seq.peek() == seq {
                                                let vids: Vec<VideoItem> = page
                                                    .items
                                                    .into_iter()
                                                    .filter_map(|it| match it {
                                                        Item::Video(v) => Some(v),
                                                        _ => None,
                                                    })
                                                    .collect();
                                                remote_hist_items.set(vids);
                                                remote_hist_cont.set(page.continuation);
                                            }
                                        }
                                        Err(e) => {
                                            if *remote_hist_seq.peek() == seq {
                                                remote_hist_err.set(Some(e.to_string()));
                                            }
                                        }
                                    }
                                    if *remote_hist_seq.peek() == seq {
                                        remote_hist_loading.set(false);
                                    }
                                });
                            }
                        },
                        input {
                            class: "text-input",
                            placeholder: crate::i18n::tr(&ui_lang, "Filter watch history"),
                            value: "{cur_filter}",
                            oninput: move |e| {
                                filter_q.set(e.value());
                                history_limit.set(100);
                            },
                        }
                        if cur_hist_source == "youtube" {
                            button {
                                class: "btn",
                                r#type: "submit",
                                disabled: remote_hist_loading() || cur_filter.trim().is_empty(),
                                IconSearch { size: 15 }
                                span { {crate::i18n::tr(&ui_lang, "Search")} }
                            }
                        }
                        if !cur_filter.is_empty() || (cur_hist_source == "youtube" && remote_hist_search_q().is_some()) {
                            button {
                                class: "btn",
                                r#type: "button",
                                title: crate::i18n::tr(&ui_lang, "Clear search"),
                                aria_label: crate::i18n::tr(&ui_lang, "Clear search"),
                                style: "padding: 5px 10px;",
                                onclick: move |_| {
                                    filter_q.set(String::new());
                                    history_limit.set(100);
                                    if cur_hist_source == "youtube" && remote_hist_search_q().is_some() {
                                        remote_hist_search_q.set(None);
                                        last_hist_key.set(None);
                                        let n = *remote_hist_reload.peek() + 1;
                                        remote_hist_reload.set(n);
                                    }
                                },
                                IconClose { size: 15 }
                            }
                        }
                    }
                }
                div { class: "row-gap",
                    button {
                        class: "btn",
                        onclick: {
                            let ctx = ctx.clone();
                            move |_| {
                                let cur_enabled = nav.settings.peek().history_enabled;
                                let next = ctx.apply_settings(|st| st.history_enabled = !cur_enabled);
                                nav.settings.set(next);
                            }
                        },
                        if settings.history_enabled {
                            IconPauseCircle { size: 16 }
                            span { {crate::i18n::tr(&ui_lang, "Pause watch history")} }
                        } else {
                            IconPlay { size: 16 }
                            span { {crate::i18n::tr(&ui_lang, "Resume watch history")} }
                        }
                    }
                    if signed_in {
                        button {
                            class: "btn",
                            disabled: syncing_history(),
                            onclick: {
                                let store = ctx.store.clone();
                                let yt = ctx.yt.clone();
                                move |_| {
                                    syncing_history.set(true);
                                    status_msg.set(None);
                                    let store = store.clone();
                                    let yt = yt.clone();
                                    spawn(async move {
                                        match yt.remote_history().await {
                                            Ok(page) => {
                                                let vids: Vec<VideoItem> = page
                                                    .items
                                                    .into_iter()
                                                    .filter_map(|it| match it {
                                                        Item::Video(v) => Some(v),
                                                        _ => None,
                                                    })
                                                    .collect();
                                                let added = store.merge_remote_history(&vids);
                                                let n = *refresh_ver.peek() + 1;
                                                refresh_ver.set(n);
                                                status_msg.set(Some((false, format!("Synced history ({added} new)"))));
                                            }
                                            Err(e) => {
                                                status_msg.set(Some((true, format!("Sync failed: {e}"))));
                                            }
                                        }
                                        syncing_history.set(false);
                                    });
                                }
                            },
                            IconRefresh { size: 15 }
                            span { {if syncing_history() { crate::i18n::tr(&ui_lang, "Syncing...") } else { crate::i18n::tr(&ui_lang, "Sync History") }} }
                        }
                    }
                    if cur_hist_source == "local" {
                        button {
                            class: "btn",
                            onclick: {
                                let store = ctx.store.clone();
                                let saved_lbl = crate::i18n::tr(&ui_lang, "Saved").to_string();
                                move |_| match store
                                    .export_history_json()
                                    .map_err(|e| e.to_string())
                                    .and_then(|json| store.export_to_file("watch-history.json", json.as_bytes()))
                                {
                                    Ok(path) => {
                                        status_msg.set(Some((false, format!("{saved_lbl}: {}", path.display()))));
                                    }
                                    Err(e) => {
                                        status_msg.set(Some((true, e)));
                                    }
                                }
                            },
                            IconDownload { size: 15 }
                            span { {crate::i18n::tr(&ui_lang, "Export JSON")} }
                        }
                        button {
                            class: "btn",
                            onclick: {
                                let store = ctx.store.clone();
                                let saved_lbl = crate::i18n::tr(&ui_lang, "Saved").to_string();
                                move |_| match store
                                    .export_history_csv()
                                    .map_err(|e| e.to_string())
                                    .and_then(|csv| store.export_to_file("watch-history.csv", csv.as_bytes()))
                                {
                                    Ok(path) => {
                                        status_msg.set(Some((false, format!("{saved_lbl}: {}", path.display()))));
                                    }
                                    Err(e) => {
                                        status_msg.set(Some((true, e)));
                                    }
                                }
                            },
                            IconDownload { size: 15 }
                            span { {crate::i18n::tr(&ui_lang, "Export CSV")} }
                        }
                    }
                    if cur_hist_source == "local" && !history.is_empty() {
                        if confirm_clear() {
                            div { class: "confirm-inline",
                                span { style: "font-size: 13px;", {crate::i18n::tr(&ui_lang, "Clear all?")} }
                                button {
                                    class: "btn btn-accent",
                                    onclick: {
                                        let store = ctx.store.clone();
                                        move |_| {
                                            store.history_clear();
                                            confirm_clear.set(false);
                                            let n = *refresh_ver.peek() + 1;
                                            refresh_ver.set(n);
                                        }
                                    },
                                    {crate::i18n::tr(&ui_lang, "Confirm")}
                                }
                                button {
                                    class: "btn",
                                    onclick: move |_| confirm_clear.set(false),
                                    {crate::i18n::tr(&ui_lang, "Cancel")}
                                }
                            }
                        } else {
                            button {
                                class: "btn",
                                onclick: move |_| confirm_clear.set(true),
                                IconTrash { size: 15 }
                                span { {crate::i18n::tr(&ui_lang, "Clear History")} }
                            }
                        }
                    } else if cur_hist_source == "youtube" {
                        if has_web {
                            if confirm_clear_remote() {
                                div { class: "confirm-inline",
                                    span { style: "font-size: 13px;", {crate::i18n::tr(&ui_lang, "Clear all?")} }
                                    button {
                                        class: "btn btn-accent",
                                        disabled: clearing_remote(),
                                        onclick: {
                                            let yt = ctx.yt.clone();
                                            move |_| {
                                                clearing_remote.set(true);
                                                status_msg.set(None);
                                                let yt = yt.clone();
                                                spawn(async move {
                                                    match yt.clear_remote_history().await {
                                                        Ok(()) => {
                                                            remote_hist_items.set(Vec::new());
                                                            remote_hist_cont.set(None);
                                                            remote_hist_search_q.set(None);
                                                            status_msg.set(Some((false, "YouTube watch history cleared".into())));
                                                        }
                                                        Err(e) => {
                                                            status_msg.set(Some((true, e.to_string())));
                                                        }
                                                    }
                                                    clearing_remote.set(false);
                                                    confirm_clear_remote.set(false);
                                                });
                                            }
                                        },
                                        {crate::i18n::tr(&ui_lang, "Confirm")}
                                    }
                                    button {
                                        class: "btn",
                                        disabled: clearing_remote(),
                                        onclick: move |_| confirm_clear_remote.set(false),
                                        {crate::i18n::tr(&ui_lang, "Cancel")}
                                    }
                                }
                            } else {
                                button {
                                    class: "btn",
                                    onclick: move |_| confirm_clear_remote.set(true),
                                    IconTrash { size: 15 }
                                    span { {crate::i18n::tr(&ui_lang, "Clear YouTube history")} }
                                }
                            }
                        }
                        button {
                            class: "btn",
                            disabled: remote_hist_loading(),
                            onclick: move |_| {
                                remote_hist_search_q.set(None);
                                last_hist_key.set(None);
                                let n = *remote_hist_reload.peek() + 1;
                                remote_hist_reload.set(n);
                            },
                            IconRefresh { size: 15 }
                            span { {crate::i18n::tr(&ui_lang, "Refresh")} }
                        }
                    }
                }
            }

            if cur_hist_source == "youtube" {
                if let Some(err) = remote_hist_err() {
                    div { class: "status-box status-err",
                        p { "{err}" }
                        button {
                            class: "btn",
                            style: "margin-top: 10px;",
                            onclick: move |_| {
                                last_hist_key.set(None);
                                let n = *remote_hist_reload.peek() + 1;
                                remote_hist_reload.set(n);
                            },
                            {crate::i18n::tr(&ui_lang, "Retry")}
                        }
                    }
                } else if remote_hist_loading() {
                    div { class: "status-box", {crate::i18n::tr(&ui_lang, "Loading...")} }
                } else if filtered_remote_hist.is_empty() {
                    if !q_lower.is_empty() {
                        div { class: "status-box", {crate::i18n::tr(&ui_lang, "No matching videos.")} }
                    } else {
                        div { class: "status-box", {crate::i18n::tr(&ui_lang, "No remote history entries found.")} }
                    }
                } else {
                    div { class: "video-grid",
                        for v in filtered_remote_hist.into_iter() {
                            {
                                let vid_id = v.id.clone();
                                let prog = progress_map.get(&vid_id).copied();
                                rsx! {
                                    div { key: "rh-{vid_id}",
                                        VideoCard {
                                            video: v,
                                            progress: prog,
                                            on_open: move |vid: VideoItem| {
                                                if vid.is_short {
                                                    nav.navigate(Route::Shorts { video_id: Some(vid.id) });
                                                } else {
                                                    nav.navigate(Route::watch(vid.id, None));
                                                }
                                            },
                                            on_channel: move |cid: String| nav.navigate(Route::Channel { channel_id: cid }),
                                        }
                                        button {
                                            class: "btn",
                                            style: "margin-top: 6px; padding: 4px 10px; font-size: 12px;",
                                            onclick: {
                                                let yt = ctx.yt.clone();
                                                let store = ctx.store.clone();
                                                let rm = vid_id.clone();
                                                move |_| {
                                                    let yt = yt.clone();
                                                    let store = store.clone();
                                                    let rm = rm.clone();
                                                    spawn(async move {
                                                        match yt.remove_from_remote_history(&rm).await {
                                                            Ok(()) => {
                                                                store.history_remove(&rm);
                                                                remote_hist_items.write().retain(|x| x.id != rm);
                                                                let n = *refresh_ver.peek() + 1;
                                                                refresh_ver.set(n);
                                                            }
                                                            Err(e) => {
                                                                status_msg.set(Some((true, e.to_string())));
                                                            }
                                                        }
                                                    });
                                                }
                                            },
                                            IconTrash { size: 14 }
                                            span { {crate::i18n::tr(&ui_lang, "Remove")} }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if let Some(err) = remote_hist_more_err() {
                        div { class: "status-box status-err", "{err}" }
                    }

                    if let Some(tok) = remote_hist_cont() {
                        if settings.infinite_scroll
                            && !remote_hist_loading()
                            && !remote_hist_loading_more()
                            && remote_hist_more_err().is_none()
                        {
                            div { id: "yt-inf-lib-hist", class: "infinite-sentinel" }
                        }
                        div { class: "center-actions",
                            button {
                                class: "btn",
                                disabled: remote_hist_loading_more(),
                                onclick: {
                                    let mut btn_load = run_remote_hist_load_more.clone();
                                    move |_| {
                                        inf_triggered.set(Some(tok.clone()));
                                        btn_load(tok.clone());
                                    }
                                },
                                if remote_hist_loading_more() {
                                    {crate::i18n::tr(&ui_lang, "Loading...")}
                                } else if remote_hist_more_err().is_some() {
                                    {crate::i18n::tr(&ui_lang, "Retry")}
                                } else {
                                    {crate::i18n::tr(&ui_lang, "Load more")}
                                }
                            }
                        }
                    }
                }
            } else if history.is_empty() {
                if !q_lower.is_empty() {
                    div { class: "status-box", {crate::i18n::tr(&ui_lang, "No matching videos.")} }
                } else {
                    div { class: "status-box", {crate::i18n::tr(&ui_lang, "Watch history is empty.")} }
                }
            } else {
                div { class: "video-grid",
                    for h in history.into_iter() {
                        {
                            let vid_id = h.video.id.clone();
                            let prog = progress_map.get(&vid_id).copied();
                            rsx! {
                                div { key: "{vid_id}",
                                    VideoCard {
                                        video: h.video,
                                        progress: prog,
                                        on_open: move |vid: VideoItem| {
                                            if vid.is_short {
                                                nav.navigate(Route::Shorts { video_id: Some(vid.id) });
                                            } else {
                                                nav.navigate(Route::watch(vid.id, None));
                                            }
                                        },
                                        on_channel: move |cid: String| nav.navigate(Route::Channel { channel_id: cid }),
                                    }
                                    button {
                                        class: "btn",
                                        style: "margin-top: 6px; padding: 4px 10px; font-size: 12px;",
                                        onclick: {
                                            let store = ctx.store.clone();
                                            let rm = vid_id.clone();
                                            move |_| {
                                                store.history_remove(&rm);
                                                let n = *refresh_ver.peek() + 1;
                                                refresh_ver.set(n);
                                            }
                                        },
                                        IconTrash { size: 14 }
                                        span { {crate::i18n::tr(&ui_lang, "Remove")} }
                                    }
                                }
                            }
                        }
                    }
                }
                if has_more_local_hist {
                    div { class: "center-actions",
                        button {
                            class: "btn",
                            onclick: move |_| {
                                let next = (*history_limit.peek()).saturating_mul(2);
                                history_limit.set(next);
                            },
                            IconChevronDown { size: 16 }
                            span { {crate::i18n::tr(&ui_lang, "Load more")} }
                        }
                    }
                }
            }
        } else if active_tab() == "playlists" {
            form {
                class: "row-gap",
                style: "margin-bottom: 16px;",
                onsubmit: {
                    let store = ctx.store.clone();
                    let yt = ctx.yt.clone();
                    let created_synced_lbl =
                        crate::i18n::tr(&ui_lang, "Created and synced playlist").to_string();
                    let partial_lbl =
                        crate::i18n::tr(&ui_lang, "Created locally; sync failed").to_string();
                    move |e| {
                        e.prevent_default();
                        let name = new_playlist_name().trim().to_string();
                        if name.is_empty() || *creating_pl.peek() {
                            return;
                        }
                        if *sync_new_playlist.peek() && *auth.has_web.peek() {
                            creating_pl.set(true);
                            let privacy = *new_pl_privacy.peek();
                            let yt = yt.clone();
                            let store = store.clone();
                            let created_synced_lbl = created_synced_lbl.clone();
                            let partial_lbl = partial_lbl.clone();
                            let mut nav_c = nav;
                            spawn(async move {
                                let (lid, _yt_id, err) =
                                    crate::playlist_sync::create_playlist_synced(
                                        &yt,
                                        &store,
                                        &name,
                                        privacy,
                                        &[],
                                        true,
                                    )
                                    .await;
                                if lid > 0 {
                                    new_playlist_name.set(String::new());
                                }
                                let n = *refresh_ver.peek() + 1;
                                refresh_ver.set(n);
                                nav_c.bump_playlists();
                                last_pl_key.set(None);
                                let rn = *remote_pl_reload.peek() + 1;
                                remote_pl_reload.set(rn);
                                if let Some(err) = err {
                                    status_msg.set(Some((true, format!("{partial_lbl}: {err}"))));
                                } else {
                                    status_msg.set(Some((false, created_synced_lbl)));
                                }
                                creating_pl.set(false);
                            });
                        } else {
                            let _ = store.playlist_create(&name);
                            new_playlist_name.set(String::new());
                            let n = *refresh_ver.peek() + 1;
                            refresh_ver.set(n);
                            nav.bump_playlists();
                        }
                    }
                },
                input {
                    class: "text-input",
                    placeholder: crate::i18n::tr(&ui_lang, "New playlist name"),
                    value: "{new_playlist_name()}",
                    oninput: move |e| new_playlist_name.set(e.value()),
                }
                if has_web {
                    label { class: "row-gap", style: "gap: 6px; cursor: pointer;",
                        input {
                            r#type: "checkbox",
                            checked: sync_new_playlist(),
                            onchange: move |e| sync_new_playlist.set(e.checked()),
                        }
                        span { {crate::i18n::tr(&ui_lang, "Sync to YouTube")} }
                    }
                    if sync_new_playlist() {
                        select {
                            class: "select-ctrl",
                            value: match new_pl_privacy() {
                                PlaylistPrivacy::Public => "public",
                                PlaylistPrivacy::Unlisted => "unlisted",
                                PlaylistPrivacy::Private => "private",
                            },
                            onchange: move |e| {
                                let p = match e.value().as_str() {
                                    "public" => PlaylistPrivacy::Public,
                                    "unlisted" => PlaylistPrivacy::Unlisted,
                                    _ => PlaylistPrivacy::Private,
                                };
                                new_pl_privacy.set(p);
                            },
                            option { value: "private", selected: new_pl_privacy() == PlaylistPrivacy::Private, {crate::i18n::tr(&ui_lang, "Private")} }
                            option { value: "unlisted", selected: new_pl_privacy() == PlaylistPrivacy::Unlisted, {crate::i18n::tr(&ui_lang, "Unlisted")} }
                            option { value: "public", selected: new_pl_privacy() == PlaylistPrivacy::Public, {crate::i18n::tr(&ui_lang, "Public")} }
                        }
                    }
                }
                button {
                    class: "btn btn-primary",
                    r#type: "submit",
                    disabled: creating_pl() || new_playlist_name().trim().is_empty(),
                    IconPlus { size: 15 }
                    span { {if creating_pl() { crate::i18n::tr(&ui_lang, "Creating...") } else { crate::i18n::tr(&ui_lang, "Create playlist") }} }
                }
            }

            div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 10px;",
                h2 { style: "font-size: 16px; font-weight: 700;", {crate::i18n::tr(&ui_lang, "Local Playlists")} }
                if signed_in {
                    button {
                        class: "btn",
                        disabled: syncing_playlists(),
                        onclick: {
                            let yt = ctx.yt.clone();
                            let store = ctx.store.clone();
                            let synced_lbl = crate::i18n::tr(&ui_lang, "Playlists synced").to_string();
                            let failed_lbl = crate::i18n::tr(&ui_lang, "Sync failed").to_string();
                            let mut nav_s = nav;
                            move |_| {
                                syncing_playlists.set(true);
                                status_msg.set(None);
                                let yt = yt.clone();
                                let store = store.clone();
                                let synced_lbl = synced_lbl.clone();
                                let failed_lbl = failed_lbl.clone();
                                spawn(async move {
                                    match crate::playlist_sync::sync_playlists_with_cloud(
                                        &yt,
                                        &store,
                                        yt.has_web_auth(),
                                    )
                                    .await
                                    {
                                        Ok(report) => {
                                            let combined: Vec<PlaylistItem> = report
                                                .snapshot
                                                .owned
                                                .into_iter()
                                                .chain(report.snapshot.saved)
                                                .collect();
                                            remote_playlists.set(combined);
                                            remote_pl_err.set(None);
                                            let n = *refresh_ver.peek() + 1;
                                            refresh_ver.set(n);
                                            nav_s.bump_playlists();
                                            if report.errors.is_empty() {
                                                status_msg.set(Some((false, synced_lbl)));
                                            } else {
                                                status_msg.set(Some((
                                                    true,
                                                    format!("{failed_lbl}: {}", report.errors.join("; ")),
                                                )));
                                            }
                                        }
                                        Err(e) => {
                                            status_msg.set(Some((true, format!("{failed_lbl}: {e}"))));
                                        }
                                    }
                                    syncing_playlists.set(false);
                                });
                            }
                        },
                        IconRefresh { size: 15 }
                        span { {if syncing_playlists() { crate::i18n::tr(&ui_lang, "Syncing...") } else { crate::i18n::tr(&ui_lang, "Sync Playlists") }} }
                    }
                }
            }
            div { class: "video-grid", style: "margin-bottom: 24px;",
                for pl in playlists.into_iter() {
                    {
                        let pid = pl.id;
                        let pl_yt_id = pl.yt_id.clone();
                        let pl_yt_id_del = pl.yt_id.clone();
                        let pl_is_synced = pl_yt_id.as_deref().is_some_and(|s| !s.trim().is_empty());
                        let pl_name = display_local_playlist_name(&pl.name, pl.protected);
                        let is_renaming = renaming_local_id() == Some(pid);
                        let is_confirming_del = confirm_delete_pl() == Some(pid);
                        let thumb_src = pl.thumbnail.as_deref().filter(|s| !s.trim().is_empty());
                        let count_label = format_video_count(pl.count);
                        rsx! {
                            div { class: "panel-card", key: "{pid}",
                                div {
                                    style: "cursor: pointer;",
                                    onclick: move |_| nav.navigate(Route::Playlist {
                                        playlist_id: pid.to_string(),
                                        is_local: true,
                                    }),
                                    div { class: "thumb-wrap", style: "margin-bottom: 8px;",
                                        if let Some(thumb) = thumb_src {
                                            img { class: "thumb-img", src: "{thumb}", loading: "lazy" }
                                        } else {
                                            div {
                                                class: "thumb-img",
                                                style: "display: flex; align-items: center; justify-content: center; color: var(--text-muted); font-size: 12px;",
                                                {crate::i18n::tr(&ui_lang, "Empty playlist")}
                                            }
                                        }
                                        span {
                                            class: "badge-duration",
                                            style: "display: inline-flex; align-items: center; gap: 4px;",
                                            IconPlaylists { size: 13 }
                                            span { "{count_label}" }
                                        }
                                    }
                                    div { style: "font-weight: 700; display: flex; align-items: center; gap: 6px;",
                                        span { style: "overflow: hidden; text-overflow: ellipsis;", "{pl_name}" }
                                        if pl_is_synced {
                                            span {
                                                style: "color: var(--info); display: inline-flex; align-items: center; flex-shrink: 0;",
                                                title: crate::i18n::tr(&ui_lang, "Synced with YouTube"),
                                                IconCheck { size: 14 }
                                            }
                                        }
                                    }
                                }
                                if !pl.protected {
                                    if is_renaming {
                                        form {
                                            class: "row-gap",
                                            style: "margin-top: 8px; gap: 6px;",
                                            onsubmit: {
                                                let store = ctx.store.clone();
                                                let yt = ctx.yt.clone();
                                                move |e| {
                                                    e.prevent_default();
                                                    let trimmed = rename_local_draft().trim().to_string();
                                                    if trimmed.is_empty() {
                                                        return;
                                                    }
                                                    store.playlist_rename(pid, &trimmed);
                                                    renaming_local_id.set(None);
                                                    let n = *refresh_ver.peek() + 1;
                                                    refresh_ver.set(n);
                                                    if let Some(yt_id) = pl_yt_id.clone()
                                                        && *auth.has_web.peek()
                                                    {
                                                        let yt = yt.clone();
                                                        spawn(async move {
                                                            match yt.playlist_rename(&yt_id, &trimmed).await {
                                                                Ok(()) => {
                                                                    last_pl_key.set(None);
                                                                    let rn = *remote_pl_reload.peek() + 1;
                                                                    remote_pl_reload.set(rn);
                                                                }
                                                                Err(e) => {
                                                                    status_msg.set(Some((true, e.to_string())));
                                                                }
                                                            }
                                                        });
                                                    }
                                                }
                                            },
                                            input {
                                                class: "text-input",
                                                style: "min-width: 110px; flex: 1;",
                                                value: "{rename_local_draft()}",
                                                oninput: move |e| rename_local_draft.set(e.value()),
                                            }
                                            button {
                                                class: "btn btn-primary",
                                                r#type: "submit",
                                                style: "padding: 4px 10px; font-size: 12px;",
                                                {crate::i18n::tr(&ui_lang, "Save")}
                                            }
                                            button {
                                                class: "btn",
                                                r#type: "button",
                                                style: "padding: 4px 10px; font-size: 12px;",
                                                onclick: move |_| renaming_local_id.set(None),
                                                {crate::i18n::tr(&ui_lang, "Cancel")}
                                            }
                                        }
                                    } else {
                                        div { class: "row-gap", style: "margin-top: 8px; gap: 6px;",
                                            button {
                                                class: "btn",
                                                style: "padding: 4px 10px; font-size: 12px;",
                                                onclick: move |_| {
                                                    confirm_delete_pl.set(None);
                                                    rename_local_draft.set(pl_name.clone());
                                                    renaming_local_id.set(Some(pid));
                                                },
                                                IconEdit { size: 14 }
                                                span { {crate::i18n::tr(&ui_lang, "Rename")} }
                                            }
                                            if !pl_is_synced && has_web {
                                                button {
                                                    class: "btn",
                                                    style: "padding: 4px 10px; font-size: 12px;",
                                                    disabled: syncing_playlists(),
                                                    onclick: {
                                                        let yt = ctx.yt.clone();
                                                        let store = ctx.store.clone();
                                                        let ok_lbl = crate::i18n::tr(&ui_lang, "Playlist synced").to_string();
                                                        let mut nav_s = nav;
                                                        move |_| {
                                                            syncing_playlists.set(true);
                                                            status_msg.set(None);
                                                            let yt = yt.clone();
                                                            let store = store.clone();
                                                            let ok_lbl = ok_lbl.clone();
                                                            spawn(async move {
                                                                match crate::playlist_sync::sync_single_local_playlist(
                                                                    &yt,
                                                                    &store,
                                                                    pid,
                                                                    PlaylistPrivacy::Private,
                                                                )
                                                                .await
                                                                {
                                                                    Ok(_) => {
                                                                        let n = *refresh_ver.peek() + 1;
                                                                        refresh_ver.set(n);
                                                                        nav_s.bump_playlists();
                                                                        last_pl_key.set(None);
                                                                        let rn = *remote_pl_reload.peek() + 1;
                                                                        remote_pl_reload.set(rn);
                                                                        status_msg.set(Some((false, ok_lbl)));
                                                                    }
                                                                    Err(e) => {
                                                                        status_msg.set(Some((true, e)));
                                                                    }
                                                                }
                                                                syncing_playlists.set(false);
                                                            });
                                                        }
                                                    },
                                                    IconRefresh { size: 13 }
                                                    span { {crate::i18n::tr(&ui_lang, "Sync to YouTube")} }
                                                }
                                            }
                                            if is_confirming_del {
                                                div { class: "confirm-inline",
                                                    button {
                                                        class: "btn btn-accent",
                                                        style: "padding: 4px 10px; font-size: 12px;",
                                                        onclick: {
                                                            let store = ctx.store.clone();
                                                            let yt = ctx.yt.clone();
                                                            move |_| {
                                                                store.playlist_delete(pid);
                                                                confirm_delete_pl.set(None);
                                                                let n = *refresh_ver.peek() + 1;
                                                                refresh_ver.set(n);
                                                                if let Some(yt_id) = pl_yt_id_del.clone()
                                                                    && *auth.has_web.peek()
                                                                {
                                                                    let yt = yt.clone();
                                                                    spawn(async move {
                                                                        match yt.playlist_delete(&yt_id).await {
                                                                            Ok(()) => {
                                                                                last_pl_key.set(None);
                                                                                let rn = *remote_pl_reload.peek() + 1;
                                                                                remote_pl_reload.set(rn);
                                                                            }
                                                                            Err(e) => {
                                                                                status_msg.set(Some((true, e.to_string())));
                                                                            }
                                                                        }
                                                                    });
                                                                }
                                                            }
                                                        },
                                                        {crate::i18n::tr(&ui_lang, "Confirm")}
                                                    }
                                                    button {
                                                        class: "btn",
                                                        style: "padding: 4px 10px; font-size: 12px;",
                                                        onclick: move |_| confirm_delete_pl.set(None),
                                                        {crate::i18n::tr(&ui_lang, "Cancel")}
                                                    }
                                                }
                                            } else {
                                                button {
                                                    class: "btn",
                                                    style: "padding: 4px 10px; font-size: 12px;",
                                                    onclick: move |_| {
                                                        renaming_local_id.set(None);
                                                        confirm_delete_pl.set(Some(pid));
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
                }
            }

            if signed_in && (remote_pl_loading() || remote_pl_err().is_some() || !unmirrored_remote.is_empty() || mirrored_yt_ids.is_empty()) {
                div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 10px;",
                    h2 { style: "font-size: 16px; font-weight: 700;", {crate::i18n::tr(&ui_lang, "YouTube Playlists")} }
                    button {
                        class: "btn",
                        disabled: remote_pl_loading(),
                        onclick: move |_| {
                            last_pl_key.set(None);
                            let n = *remote_pl_reload.peek() + 1;
                            remote_pl_reload.set(n);
                        },
                        IconRefresh { size: 15 }
                        span { {crate::i18n::tr(&ui_lang, "Refresh")} }
                    }
                }

                if let Some(err) = remote_pl_err() {
                    div { class: "status-box status-err",
                        p { "{err}" }
                        button {
                            class: "btn",
                            style: "margin-top: 10px;",
                            onclick: move |_| {
                                last_pl_key.set(None);
                                let n = *remote_pl_reload.peek() + 1;
                                remote_pl_reload.set(n);
                            },
                            {crate::i18n::tr(&ui_lang, "Retry")}
                        }
                    }
                } else if remote_pl_loading() {
                    div { class: "status-box", {crate::i18n::tr(&ui_lang, "Loading...")} }
                } else if unmirrored_remote.is_empty() {
                    div { class: "status-box", {crate::i18n::tr(&ui_lang, "No YouTube playlists found.")} }
                } else {
                    div { class: "video-grid",
                        for rpl in unmirrored_remote.into_iter() {
                            PlaylistCard {
                                key: "ytpl-{rpl.id}",
                                playlist: rpl,
                                on_open: move |pid: String| nav.navigate(Route::Playlist {
                                    playlist_id: pid,
                                    is_local: false,
                                }),
                            }
                        }
                    }
                }
            }
        } else {
            h2 { style: "font-size: 16px; font-weight: 700; margin-bottom: 10px;", {crate::i18n::tr(&ui_lang, "Saved Playlists")} }
            if saved_playlists.is_empty() {
                div { class: "status-box", {crate::i18n::tr(&ui_lang, "No saved playlists yet.")} }
            } else {
                div { class: "video-grid",
                    for spl in saved_playlists.into_iter() {
                        {
                            let spl_remove = spl.clone();
                            let spl_id = spl.id.clone();
                            let store = ctx.store.clone();
                            let yt = ctx.yt.clone();
                            rsx! {
                                div { key: "saved-{spl_id}",
                                    PlaylistCard {
                                        playlist: spl,
                                        on_open: move |pid: String| nav.navigate(Route::Playlist {
                                            playlist_id: pid,
                                            is_local: false,
                                        }),
                                    }
                                    button {
                                        class: "btn",
                                        style: "margin-top: 6px; padding: 4px 10px; font-size: 12px;",
                                        onclick: move |_| {
                                            let prev_item = spl_remove.clone();
                                            store.save_playlist(&prev_item, false);
                                            let n = *refresh_ver.peek() + 1;
                                            refresh_ver.set(n);
                                            if yt.is_signed_in() && !prev_item.id.is_empty() {
                                                let yt = yt.clone();
                                                let store = store.clone();
                                                let pid = prev_item.id.clone();
                                                spawn(async move {
                                                    if let Err(e) = yt.playlist_save_to_library(&pid, false).await {
                                                        store.save_playlist(&prev_item, true);
                                                        let n = *refresh_ver.peek() + 1;
                                                        refresh_ver.set(n);
                                                        status_msg.set(Some((true, e.to_string())));
                                                    }
                                                });
                                            }
                                        },
                                        IconTrash { size: 14 }
                                        span { {crate::i18n::tr(&ui_lang, "Remove")} }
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
