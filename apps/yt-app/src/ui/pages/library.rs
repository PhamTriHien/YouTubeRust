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

fn trigger_cloud_reload(
    mut last_pl_key: Signal<Option<(u64, u64)>>,
    mut remote_pl_reload: Signal<u64>,
) {
    last_pl_key.set(None);
    let n = *remote_pl_reload.peek() + 1;
    remote_pl_reload.set(n);
}

fn render_cloud_signin_box(mut auth: AuthState, ui_lang: &str) -> Element {
    rsx! {
        div { class: "status-box",
            p { {crate::i18n::tr(ui_lang, "Sign in to sync your YouTube playlists")} }
            button {
                class: "btn btn-primary",
                style: "margin-top: 10px;",
                onclick: move |_| auth.open_add_account(),
                {crate::i18n::tr(ui_lang, "Sign in")}
            }
        }
    }
}

fn render_cloud_list_header(
    ui_lang: &str,
    title_key: &'static str,
    cloud_loading: bool,
    last_pl_key: Signal<Option<(u64, u64)>>,
    remote_pl_reload: Signal<u64>,
) -> Element {
    rsx! {
        div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 10px;",
            h2 { style: "font-size: 16px; font-weight: 700;", {crate::i18n::tr(ui_lang, title_key)} }
            button {
                class: "btn",
                disabled: cloud_loading,
                onclick: move |_| trigger_cloud_reload(last_pl_key, remote_pl_reload),
                IconRefresh { size: 15 }
                span {
                    {if cloud_loading {
                        crate::i18n::tr(ui_lang, "Refreshing...")
                    } else {
                        crate::i18n::tr(ui_lang, "Refresh")
                    }}
                }
            }
        }
    }
}

fn render_cloud_error_box(
    ui_lang: &str,
    err: &str,
    last_pl_key: Signal<Option<(u64, u64)>>,
    remote_pl_reload: Signal<u64>,
) -> Element {
    rsx! {
        div { class: "status-box status-err",
            p { "{err}" }
            button {
                class: "btn",
                style: "margin-top: 10px;",
                onclick: move |_| trigger_cloud_reload(last_pl_key, remote_pl_reload),
                {crate::i18n::tr(ui_lang, "Retry")}
            }
        }
    }
}

#[component]
pub fn LibraryPage(initial_tab: String) -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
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
    let mut new_pl_privacy = use_signal(|| PlaylistPrivacy::Private);
    let mut creating_pl = use_signal(|| false);

    let mut confirm_delete_id = use_signal(|| None::<String>);
    let mut renaming_id = use_signal(|| None::<String>);
    let mut rename_draft = use_signal(String::new);
    let mut busy_pl_id = use_signal(|| None::<String>);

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

    let remote_pl_reload = use_signal(|| 0u64);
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
        let tab = active_tab();
        if !signed {
            if last_pl_key.peek().is_some() {
                last_pl_key.set(None);
            }
            return;
        }
        if tab != "playlists" && tab != "saved" {
            return;
        }
        let tick = *remote_pl_reload.read();
        let key = (ver, tick);
        if last_pl_key.peek().as_ref() == Some(&key) {
            return;
        }
        last_pl_key.set(Some(key));
        let yt = ctx_pl.yt.clone();
        spawn(async move {
            if crate::playlist_sync::refresh_cloud_playlists(&yt, auth)
                .await
                .is_ok()
            {
                nav_pl_fx.bump_playlists();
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
    let signed_in = *auth.signed_in.read();
    let has_web = *auth.has_web.read();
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

    let progress_map = ctx.store.progress_map();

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
                        renaming_id.set(None);
                        confirm_delete_id.set(None);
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
                        renaming_id.set(None);
                        confirm_delete_id.set(None);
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
                        renaming_id.set(None);
                        confirm_delete_id.set(None);
                    },
                    IconBookmark { size: 16 }
                    span { {crate::i18n::tr(&ui_lang, "Saved Playlists")} }
                }
            }
            div { class: "row-gap",
                button {
                    class: "btn",
                    onclick: move |_| nav.navigate(Route::Playlist {
                        playlist_id: "WL".into(),
                    }),
                    IconWatchLater { size: 16 }
                    span { {crate::i18n::tr(&ui_lang, "Watch Later")} }
                }
                button {
                    class: "btn",
                    onclick: move |_| nav.navigate(Route::Playlist {
                        playlist_id: "LL".into(),
                    }),
                    IconLiked { size: 16 }
                    span { {crate::i18n::tr(&ui_lang, "Liked Videos")} }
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

        {
            let tab_panel_body = rsx! {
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
            if !signed_in {
                {render_cloud_signin_box(auth, &ui_lang)}
            } else {
                if has_web {
                    form {
                        class: "row-gap",
                        style: "margin-bottom: 16px;",
                        onsubmit: {
                            let yt = ctx.yt.clone();
                            let created_lbl = crate::i18n::tr(&ui_lang, "Playlist created").to_string();
                            let mut nav_c = nav;
                            move |e| {
                                e.prevent_default();
                                let name = new_playlist_name.peek().trim().to_string();
                                if name.is_empty() || *creating_pl.peek() {
                                    return;
                                }
                                creating_pl.set(true);
                                status_msg.set(None);
                                let privacy = *new_pl_privacy.peek();
                                let yt = yt.clone();
                                let created_lbl = created_lbl.clone();
                                spawn(async move {
                                    match yt.playlist_create(&name, privacy, &[]).await {
                                        Ok(_) => {
                                            new_playlist_name.set(String::new());
                                            status_msg.set(Some((false, created_lbl)));
                                            if crate::playlist_sync::refresh_cloud_playlists(&yt, auth)
                                                .await
                                                .is_ok()
                                            {
                                                nav_c.bump_playlists();
                                            }
                                        }
                                        Err(err) => {
                                            status_msg.set(Some((true, err.to_string())));
                                        }
                                    }
                                    creating_pl.set(false);
                                });
                            }
                        },
                        input {
                            class: "text-input",
                            placeholder: crate::i18n::tr(&ui_lang, "New playlist name"),
                            value: "{new_playlist_name()}",
                            oninput: move |e| new_playlist_name.set(e.value()),
                        }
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
                        button {
                            class: "btn btn-primary",
                            r#type: "submit",
                            disabled: creating_pl() || new_playlist_name().trim().is_empty(),
                            IconPlus { size: 15 }
                            span { {if creating_pl() { crate::i18n::tr(&ui_lang, "Creating...") } else { crate::i18n::tr(&ui_lang, "Create playlist") }} }
                        }
                    }
                } else {
                    div {
                        class: "status-box row-gap",
                        style: "justify-content: space-between; margin-bottom: 16px; padding: 10px 14px;",
                        span { {crate::i18n::tr(&ui_lang, "Connect Browser or Cookies to manage playlists")} }
                        button {
                            class: "btn",
                            onclick: move |_| auth.open_connect_method(),
                            {crate::i18n::tr(&ui_lang, "Connect another method")}
                        }
                    }
                }

                {
                    let cloud_loading = *auth.cloud_playlists_loading.read();
                    let cloud_error = auth.cloud_playlists_error.read().clone();
                    let owned: Vec<PlaylistItem> = auth.cloud_owned_playlists.read().clone();
                    rsx! {
                        {render_cloud_list_header(
                            &ui_lang,
                            "Playlists",
                            cloud_loading,
                            last_pl_key,
                            remote_pl_reload,
                        )}

                        if let Some(err) = cloud_error {
                            {render_cloud_error_box(&ui_lang, &err, last_pl_key, remote_pl_reload)}
                        } else if cloud_loading && owned.is_empty() {
                            div { class: "status-box", {crate::i18n::tr(&ui_lang, "Loading...")} }
                        } else if owned.is_empty() {
                            div { class: "status-box", {crate::i18n::tr(&ui_lang, "No YouTube playlists found.")} }
                        } else {
                            div { class: "video-grid",
                                for rpl in owned.into_iter() {
                                    {
                                        let pid = rpl.id.clone();
                                        let pl_title = rpl.title.clone();
                                        let is_renaming = renaming_id().as_deref() == Some(pid.as_str());
                                        let is_confirming_del = confirm_delete_id().as_deref() == Some(pid.as_str());
                                        let is_busy = busy_pl_id().as_deref() == Some(pid.as_str());
                                        let thumb_src = rpl.thumbnail.as_deref().filter(|s| !s.trim().is_empty());
                                        let count_label = rpl.video_count_text.as_deref().filter(|s| !s.trim().is_empty());
                                        rsx! {
                                            div { class: "panel-card", key: "ytpl-{pid}",
                                                div {
                                                    style: "cursor: pointer;",
                                                    onclick: {
                                                        let pid = pid.clone();
                                                        move |_| nav.navigate(Route::Playlist {
                                                            playlist_id: pid.clone(),
                                                        })
                                                    },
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
                                                        if let Some(cnt) = count_label {
                                                            span {
                                                                class: "badge-duration",
                                                                style: "display: inline-flex; align-items: center; gap: 4px;",
                                                                IconPlaylists { size: 13 }
                                                                span { "{cnt}" }
                                                            }
                                                        }
                                                    }
                                                    div {
                                                        style: "font-weight: 700; display: flex; align-items: center; gap: 6px;",
                                                        title: "{pl_title}",
                                                        span { style: "overflow: hidden; text-overflow: ellipsis;", "{pl_title}" }
                                                    }
                                                }
                                                if has_web {
                                                    if is_renaming {
                                                        form {
                                                            class: "row-gap",
                                                            style: "margin-top: 8px; gap: 6px;",
                                                            onsubmit: {
                                                                let yt = ctx.yt.clone();
                                                                let pid = pid.clone();
                                                                let renamed_lbl = crate::i18n::tr(&ui_lang, "Playlist renamed").to_string();
                                                                let mut nav_r = nav;
                                                                move |e| {
                                                                    e.prevent_default();
                                                                    let trimmed = rename_draft.peek().trim().to_string();
                                                                    if trimmed.is_empty() || busy_pl_id.peek().is_some() {
                                                                        return;
                                                                    }
                                                                    busy_pl_id.set(Some(pid.clone()));
                                                                    status_msg.set(None);
                                                                    let yt = yt.clone();
                                                                    let pid = pid.clone();
                                                                    let renamed_lbl = renamed_lbl.clone();
                                                                    spawn(async move {
                                                                        match yt.playlist_rename(&pid, &trimmed).await {
                                                                            Ok(()) => {
                                                                                renaming_id.set(None);
                                                                                status_msg.set(Some((false, renamed_lbl)));
                                                                                if crate::playlist_sync::refresh_cloud_playlists(&yt, auth)
                                                                                    .await
                                                                                    .is_ok()
                                                                                {
                                                                                    nav_r.bump_playlists();
                                                                                }
                                                                            }
                                                                            Err(err) => {
                                                                                status_msg.set(Some((true, err.to_string())));
                                                                            }
                                                                        }
                                                                        busy_pl_id.set(None);
                                                                    });
                                                                }
                                                            },
                                                            input {
                                                                class: "text-input",
                                                                style: "min-width: 110px; flex: 1;",
                                                                value: "{rename_draft()}",
                                                                oninput: move |e| rename_draft.set(e.value()),
                                                            }
                                                            button {
                                                                class: "btn btn-primary",
                                                                r#type: "submit",
                                                                disabled: is_busy || rename_draft().trim().is_empty(),
                                                                style: "padding: 4px 10px; font-size: 12px;",
                                                                {crate::i18n::tr(&ui_lang, "Save")}
                                                            }
                                                            button {
                                                                class: "btn",
                                                                r#type: "button",
                                                                disabled: is_busy,
                                                                style: "padding: 4px 10px; font-size: 12px;",
                                                                onclick: move |_| renaming_id.set(None),
                                                                {crate::i18n::tr(&ui_lang, "Cancel")}
                                                            }
                                                        }
                                                    } else {
                                                        div { class: "row-gap", style: "margin-top: 8px; gap: 6px;",
                                                            button {
                                                                class: "btn",
                                                                style: "padding: 4px 10px; font-size: 12px;",
                                                                disabled: busy_pl_id().is_some(),
                                                                onclick: {
                                                                    let pid = pid.clone();
                                                                    let title = pl_title.clone();
                                                                    move |_| {
                                                                        confirm_delete_id.set(None);
                                                                        rename_draft.set(title.clone());
                                                                        renaming_id.set(Some(pid.clone()));
                                                                    }
                                                                },
                                                                IconEdit { size: 14 }
                                                                span { {crate::i18n::tr(&ui_lang, "Rename")} }
                                                            }
                                                            if is_confirming_del {
                                                                div { class: "confirm-inline",
                                                                    button {
                                                                        class: "btn btn-accent",
                                                                        style: "padding: 4px 10px; font-size: 12px;",
                                                                        disabled: is_busy,
                                                                        onclick: {
                                                                            let yt = ctx.yt.clone();
                                                                            let pid = pid.clone();
                                                                            let mut nav_d = nav;
                                                                            move |_| {
                                                                                if busy_pl_id.peek().is_some() {
                                                                                    return;
                                                                                }
                                                                                busy_pl_id.set(Some(pid.clone()));
                                                                                status_msg.set(None);
                                                                                let yt = yt.clone();
                                                                                let pid = pid.clone();
                                                                                spawn(async move {
                                                                                    match yt.playlist_delete(&pid).await {
                                                                                        Ok(()) => {
                                                                                            confirm_delete_id.set(None);
                                                                                            if crate::playlist_sync::refresh_cloud_playlists(&yt, auth)
                                                                                                .await
                                                                                                .is_ok()
                                                                                            {
                                                                                                nav_d.bump_playlists();
                                                                                            }
                                                                                        }
                                                                                        Err(err) => {
                                                                                            status_msg.set(Some((true, err.to_string())));
                                                                                            confirm_delete_id.set(None);
                                                                                        }
                                                                                    }
                                                                                    busy_pl_id.set(None);
                                                                                });
                                                                            }
                                                                        },
                                                                        {if is_busy { crate::i18n::tr(&ui_lang, "Deleting...") } else { crate::i18n::tr(&ui_lang, "Confirm") }}
                                                                    }
                                                                    button {
                                                                        class: "btn",
                                                                        style: "padding: 4px 10px; font-size: 12px;",
                                                                        disabled: is_busy,
                                                                        onclick: move |_| confirm_delete_id.set(None),
                                                                        {crate::i18n::tr(&ui_lang, "Cancel")}
                                                                    }
                                                                }
                                                            } else {
                                                                button {
                                                                    class: "btn",
                                                                    style: "padding: 4px 10px; font-size: 12px;",
                                                                    disabled: busy_pl_id().is_some(),
                                                                    onclick: {
                                                                        let pid = pid.clone();
                                                                        move |_| {
                                                                            renaming_id.set(None);
                                                                            confirm_delete_id.set(Some(pid.clone()));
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
                                }
                            }
                        }
                    }
                }
            }
        } else {
            if !signed_in {
                {render_cloud_signin_box(auth, &ui_lang)}
            } else {
                {
                    let cloud_loading = *auth.cloud_playlists_loading.read();
                    let cloud_error = auth.cloud_playlists_error.read().clone();
                    let saved: Vec<PlaylistItem> = auth.cloud_saved_playlists.read().clone();
                    rsx! {
                        {render_cloud_list_header(
                            &ui_lang,
                            "Saved Playlists",
                            cloud_loading,
                            last_pl_key,
                            remote_pl_reload,
                        )}

                        if let Some(err) = cloud_error {
                            {render_cloud_error_box(&ui_lang, &err, last_pl_key, remote_pl_reload)}
                        } else if cloud_loading && saved.is_empty() {
                            div { class: "status-box", {crate::i18n::tr(&ui_lang, "Loading...")} }
                        } else if saved.is_empty() {
                            div { class: "status-box", {crate::i18n::tr(&ui_lang, "No saved playlists yet.")} }
                        } else {
                            div { class: "video-grid",
                                for spl in saved.into_iter() {
                                    {
                                        let spl_id = spl.id.clone();
                                        let is_removing = busy_pl_id().as_deref() == Some(spl_id.as_str());
                                        let yt = ctx.yt.clone();
                                        let mut nav_rm = nav;
                                        rsx! {
                                            div { key: "saved-{spl_id}",
                                                PlaylistCard {
                                                    playlist: spl,
                                                    on_open: move |pid: String| nav.navigate(Route::Playlist {
                                                        playlist_id: pid,
                                                    }),
                                                }
                                                button {
                                                    class: "btn",
                                                    style: "margin-top: 6px; padding: 4px 10px; font-size: 12px;",
                                                    disabled: busy_pl_id().is_some(),
                                                    onclick: move |_| {
                                                        if busy_pl_id.peek().is_some() {
                                                            return;
                                                        }
                                                        busy_pl_id.set(Some(spl_id.clone()));
                                                        status_msg.set(None);
                                                        let yt = yt.clone();
                                                        let pid = spl_id.clone();
                                                        spawn(async move {
                                                            match yt.playlist_save_to_library(&pid, false).await {
                                                                Ok(()) => {
                                                                    if crate::playlist_sync::refresh_cloud_playlists(&yt, auth)
                                                                        .await
                                                                        .is_ok()
                                                                    {
                                                                        nav_rm.bump_playlists();
                                                                    }
                                                                }
                                                                Err(e) => {
                                                                    status_msg.set(Some((true, e.to_string())));
                                                                }
                                                            }
                                                            busy_pl_id.set(None);
                                                        });
                                                    },
                                                    IconTrash { size: 14 }
                                                    span { {if is_removing { crate::i18n::tr(&ui_lang, "Loading...") } else { crate::i18n::tr(&ui_lang, "Remove") }} }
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
            };
            rsx! {
                for (tk, body) in std::iter::once((active_tab(), tab_panel_body)) {
                    div {
                        key: "{tk}",
                        class: "tab-panel-enter",
                        {body}
                    }
                }
            }
        }
    }
}
