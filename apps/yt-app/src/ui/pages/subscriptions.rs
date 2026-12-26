use crate::state::{AppContext, AuthState, FeedSnapshot, NavState, Route};
use crate::ui::cards::VideoCard;
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::collections::{HashMap, HashSet};
use yt_core::{Item, VideoItem};
use yt_store::is_filtered;

const MAX_SUBS_ITEMS: usize = 240;

fn channel_initial(name: &str) -> String {
    name.trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "C".to_string())
}

fn is_unwatched(v: &VideoItem) -> bool {
    v.watched_percent.is_none_or(|p| p < 90)
}

fn matches_channel_filter(v: &VideoItem, filter: &Option<(String, String)>) -> bool {
    let Some((cid, cname)) = filter else {
        return true;
    };
    if !cid.is_empty() && v.channel_id.as_deref() == Some(cid.as_str()) {
        return true;
    }
    !cname.is_empty() && v.channel_name.eq_ignore_ascii_case(cname)
}

#[derive(Clone, PartialEq)]
struct StripChannel {
    id: String,
    name: String,
    avatar: Option<String>,
}

#[component]
pub fn SubscriptionsPage() -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();

    let mut source_mode = use_signal(|| "youtube");
    let mut syncing = use_signal(|| false);
    let mut progress_text = use_signal(String::new);
    let mut selected_channel = use_signal(|| None::<(String, String)>);
    let mut unwatched_only = use_signal(|| false);

    let initial_signed = *auth.signed_in.peek();
    let initial_ver = *auth.version.peek();
    let initial_snap = if initial_signed {
        ctx.get_feed_snapshot("subscriptions", initial_ver)
            .filter(|s| !s.items.is_empty())
    } else {
        None
    };

    let mut yt_items = use_signal(|| {
        initial_snap
            .as_ref()
            .map(|s| {
                s.items
                    .iter()
                    .filter_map(|it| match it {
                        Item::Video(v) => Some(v.clone()),
                        _ => None,
                    })
                    .collect::<Vec<VideoItem>>()
            })
            .unwrap_or_default()
    });
    let mut yt_cont = use_signal(|| initial_snap.as_ref().and_then(|s| s.continuation.clone()));
    let mut yt_loading = use_signal(|| false);
    let mut yt_loading_more = use_signal(|| false);
    let mut yt_error = use_signal(|| None::<String>);
    let mut yt_more_error = use_signal(|| None::<String>);
    let mut yt_reload_tick = use_signal(|| 0u64);
    let mut yt_seq = use_signal(|| 0u64);
    let mut inf_epoch = use_signal(|| 0u64);
    let mut inf_triggered = use_signal(|| None::<String>);

    use_drop(|| {
        crate::ui::shell::stop_infinite_observer("yt-inf-subs");
    });

    let mut last_subs_auth_ver = use_signal(|| None::<u64>);
    let mut last_yt_key = use_signal(|| initial_snap.as_ref().map(|_| (initial_ver, 0u64)));
    let mut prev_subs = use_signal(|| None::<(u64, HashMap<String, String>)>);

    let ctx_purge = ctx.clone();
    use_effect(move || {
        let signed = *auth.signed_in.read();
        let ver = *auth.version.read();
        let cur_map: HashMap<String, String> = auth
            .cloud_subscriptions
            .read()
            .iter()
            .filter(|c| !c.id.is_empty())
            .map(|c| (c.id.clone(), c.name.clone()))
            .collect();

        if !signed {
            prev_subs.set(None);
            if selected_channel.peek().is_some() {
                selected_channel.set(None);
            }
            return;
        }

        let prev_snap = prev_subs.peek().clone();
        let dropped: Vec<(String, String)> = match prev_snap {
            Some((prev_ver, ref prev_map)) if prev_ver == ver => prev_map
                .iter()
                .filter(|(id, _)| !cur_map.contains_key(*id))
                .map(|(id, name)| (id.clone(), name.clone()))
                .collect(),
            Some(_) => {
                if selected_channel.peek().is_some() {
                    selected_channel.set(None);
                }
                Vec::new()
            }
            None => Vec::new(),
        };

        if !cur_map.is_empty() || matches!(prev_snap, Some((prev_ver, _)) if prev_ver == ver) {
            prev_subs.set(Some((ver, cur_map)));
        } else {
            prev_subs.set(None);
        }

        if !dropped.is_empty() {
            let dropped_ids: HashSet<&str> = dropped.iter().map(|(id, _)| id.as_str()).collect();
            let dropped_names: Vec<&str> = dropped
                .iter()
                .map(|(_, name)| name.as_str())
                .filter(|n| !n.is_empty())
                .collect();
            yt_items.write().retain(|v| {
                if let Some(cid) = v.channel_id.as_deref().filter(|s| !s.is_empty()) {
                    !dropped_ids.contains(cid)
                } else {
                    !dropped_names
                        .iter()
                        .any(|dn| v.channel_name.eq_ignore_ascii_case(dn))
                }
            });
            let sel_dropped = selected_channel
                .peek()
                .as_ref()
                .is_some_and(|(sel_id, sel_name)| {
                    (!sel_id.is_empty() && dropped_ids.contains(sel_id.as_str()))
                        || (!sel_name.is_empty()
                            && dropped_names
                                .iter()
                                .any(|dn| sel_name.eq_ignore_ascii_case(dn)))
                });
            if sel_dropped {
                selected_channel.set(None);
            }
            ctx_purge.feed_snapshots.lock().remove("subscriptions");
        }
    });

    let ctx_subs = ctx.clone();
    let mut nav_subs = nav;
    use_effect(move || {
        let signed = *auth.signed_in.read();
        let ver = *auth.version.read();
        if !signed {
            if last_subs_auth_ver.peek().is_some() {
                last_subs_auth_ver.set(None);
            }
            return;
        }
        if last_subs_auth_ver.peek().as_ref() == Some(&ver) {
            return;
        }
        last_subs_auth_ver.set(Some(ver));
        if auth.cloud_subscriptions.peek().is_empty()
            && !*auth.cloud_subscriptions_loading.peek()
        {
            let yt = ctx_subs.yt.clone();
            spawn(async move {
                if crate::playlist_sync::refresh_cloud_subscriptions(&yt, auth)
                    .await
                    .is_ok()
                {
                    nav_subs.bump_subs();
                }
            });
        }
    });

    let ctx_yt = ctx.clone();
    use_effect(move || {
        let signed = *auth.signed_in.read();
        let ver = *auth.version.read();
        let tick = *yt_reload_tick.read();

        if !signed {
            if *source_mode.peek() != "youtube" {
                source_mode.set("youtube");
            }
            if last_yt_key.peek().is_some() {
                last_yt_key.set(None);
                let seq = *yt_seq.peek() + 1;
                yt_seq.set(seq);
                yt_items.set(Vec::new());
                yt_cont.set(None);
                yt_loading.set(false);
                yt_loading_more.set(false);
                yt_error.set(None);
                yt_more_error.set(None);
                inf_triggered.set(None);
            }
            return;
        }

        if source_mode() != "youtube" {
            return;
        }

        let key = (ver, tick);
        if last_yt_key.peek().as_ref() == Some(&key) {
            return;
        }
        last_yt_key.set(Some(key));

        let seq = *yt_seq.peek() + 1;
        yt_seq.set(seq);
        yt_loading.set(true);
        yt_loading_more.set(false);
        yt_error.set(None);
        yt_more_error.set(None);
        yt_items.set(Vec::new());
        yt_cont.set(None);
        inf_triggered.set(None);

        let yt = ctx_yt.yt.clone();
        let ctx_save = ctx_yt.clone();
        spawn(async move {
            match yt.subscriptions_feed().await {
                Ok(page) => {
                    if *yt_seq.peek() == seq {
                        let mut videos: Vec<VideoItem> = page
                            .items
                            .into_iter()
                            .filter_map(|it| match it {
                                Item::Video(v) => Some(v),
                                _ => None,
                            })
                            .collect();
                        let hit_cap = videos.len() >= MAX_SUBS_ITEMS;
                        videos.truncate(MAX_SUBS_ITEMS);
                        let next_cont = if hit_cap { None } else { page.continuation };
                        if !videos.is_empty() {
                            ctx_save.put_feed_snapshot(
                                "subscriptions".to_string(),
                                FeedSnapshot {
                                    auth_ver: ver,
                                    selected_tab: "youtube".to_string(),
                                    active_chip_title: None,
                                    selected_chip: None,
                                    home_chips: Vec::new(),
                                    items: videos.iter().cloned().map(Item::Video).collect(),
                                    continuation: next_cont.clone(),
                                    updated_at: std::time::Instant::now(),
                                },
                            );
                        }
                        yt_items.set(videos);
                        yt_cont.set(next_cont);
                        yt_loading.set(false);
                    }
                }
                Err(e) => {
                    if *yt_seq.peek() == seq {
                        yt_error.set(Some(e.to_string()));
                        yt_loading.set(false);
                    }
                }
            }
        });
    });

    let run_yt_load_more = {
        let ctx_more = ctx.clone();
        move |token: String| {
            if *yt_loading_more.peek() {
                return;
            }
            let seq = *yt_seq.peek();
            yt_loading_more.set(true);
            yt_more_error.set(None);
            let yt = ctx_more.yt.clone();
            let ctx_save = ctx_more.clone();
            spawn(async move {
                let res = yt.authed_browse_continue(&token).await;
                if *yt_seq.peek() == seq {
                    match res {
                        Ok(page) => {
                            let (snap_items, hit_cap): (Vec<Item>, bool) = {
                                let mut existing = yt_items.write();
                                let mut seen: HashSet<String> =
                                    existing.iter().map(|v| v.id.clone()).collect();
                                for it in page.items {
                                    if existing.len() >= MAX_SUBS_ITEMS {
                                        break;
                                    }
                                    if let Item::Video(v) = it
                                        && seen.insert(v.id.clone())
                                    {
                                        existing.push(v);
                                    }
                                }
                                let hit_cap = existing.len() >= MAX_SUBS_ITEMS;
                                (existing.iter().cloned().map(Item::Video).collect(), hit_cap)
                            };
                            let next_cont = if hit_cap { None } else { page.continuation };
                            if !snap_items.is_empty() {
                                ctx_save.put_feed_snapshot(
                                    "subscriptions".to_string(),
                                    FeedSnapshot {
                                        auth_ver: *auth.version.peek(),
                                        selected_tab: "youtube".to_string(),
                                        active_chip_title: None,
                                        selected_chip: None,
                                        home_chips: Vec::new(),
                                        items: snap_items,
                                        continuation: next_cont.clone(),
                                        updated_at: std::time::Instant::now(),
                                    },
                                );
                            }
                            yt_cont.set(next_cont);
                        }
                        Err(e) => yt_more_error.set(Some(e.to_string())),
                    }
                    yt_loading_more.set(false);
                }
            });
        }
    };

    let inf_load_more = run_yt_load_more.clone();
    use_effect(move || {
        let enabled = nav.settings.read().infinite_scroll;
        let signed = *auth.signed_in.read();
        let is_yt = source_mode() == "youtube";
        let is_loading = yt_loading();
        let is_loading_more = yt_loading_more();
        let has_err = yt_more_error().is_some();
        let cont = yt_cont();
        let item_count = yt_items.read().len();
        let next_ep = *inf_epoch.peek() + 1;
        inf_epoch.set(next_ep);

        if !enabled
            || !signed
            || !is_yt
            || is_loading
            || is_loading_more
            || has_err
            || item_count >= MAX_SUBS_ITEMS
        {
            crate::ui::shell::stop_infinite_observer("yt-inf-subs");
            return;
        }
        let Some(token) = cont else {
            crate::ui::shell::stop_infinite_observer("yt-inf-subs");
            return;
        };
        if inf_triggered.peek().as_deref() == Some(token.as_str()) {
            crate::ui::shell::stop_infinite_observer("yt-inf-subs");
            return;
        }
        let mut eval = crate::ui::shell::observe_infinite_sentinel("yt-inf-subs");
        let mut trigger_load = inf_load_more.clone();
        spawn(async move {
            if let Ok(true) = eval.recv::<bool>().await {
                if *inf_epoch.peek() != next_ep
                    || !*auth.signed_in.peek()
                    || *source_mode.peek() != "youtube"
                    || *yt_loading.peek()
                    || *yt_loading_more.peek()
                    || yt_more_error.peek().is_some()
                    || yt_cont.peek().as_deref() != Some(token.as_str())
                    || inf_triggered.peek().as_deref() == Some(token.as_str())
                {
                    return;
                }
                inf_triggered.set(Some(token.clone()));
                trigger_load(token);
            }
        });
    });

    let signed_in = *auth.signed_in.read();
    let cur_source = source_mode();
    let settings = nav.settings.read().clone();
    let ui_lang = settings.ui_language.clone();
    let cloud_subs = auth.cloud_subscriptions.read().clone();
    let ch_filter = selected_channel();
    let only_unwatched = unwatched_only();

    let raw_yt = yt_items.read().clone();
    let strip_channels: Vec<StripChannel> = if signed_in {
        let mut seen = HashSet::new();
        let mut merged = Vec::new();
        for s in &cloud_subs {
            let key = if !s.id.is_empty() {
                s.id.clone()
            } else {
                s.name.to_lowercase()
            };
            if !key.is_empty() && seen.insert(key) {
                merged.push(StripChannel {
                    id: s.id.clone(),
                    name: s.name.clone(),
                    avatar: s.avatar.clone(),
                });
            }
        }
        for v in &raw_yt {
            let key = v
                .channel_id
                .clone()
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| v.channel_name.to_lowercase());
            if !key.is_empty() && seen.insert(key) {
                merged.push(StripChannel {
                    id: v.channel_id.clone().unwrap_or_default(),
                    name: v.channel_name.clone(),
                    avatar: v.channel_avatar.clone(),
                });
            }
        }
        merged
    } else {
        Vec::new()
    };

    let visible_yt: Vec<VideoItem> = raw_yt
        .iter()
        .filter(|v| !is_filtered(v, &settings))
        .filter(|v| matches_channel_filter(v, &ch_filter))
        .filter(|v| !only_unwatched || is_unwatched(v))
        .cloned()
        .collect();

    if !signed_in {
        return rsx! {
            div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 0.875rem;",
                h1 { style: "font-size: 1.25rem; font-weight: 700;", {crate::i18n::tr(&ui_lang, "Subscriptions")} }
            }
            div { class: "status-box",
                p { {crate::i18n::tr(&ui_lang, "Sign in to sync your YouTube subscriptions")} }
                button {
                    class: "btn btn-primary",
                    style: "margin-top: 0.625rem;",
                    onclick: move |_| auth.open_add_account(),
                    {crate::i18n::tr(&ui_lang, "Sign in")}
                }
            }
        };
    }

    rsx! {
        div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 0.875rem;",
            h1 { style: "font-size: 1.25rem; font-weight: 700;", {crate::i18n::tr(&ui_lang, "Subscriptions")} }
            div { class: "row-gap",
                if !progress_text().is_empty() {
                    span { class: "card-sub", "{progress_text()}" }
                }
                button {
                    class: "btn",
                    disabled: syncing(),
                    onclick: {
                        let yt = ctx.yt.clone();
                        let sync_lbl = crate::i18n::tr(&ui_lang, "Syncing...").to_string();
                        let fail_lbl = crate::i18n::tr(&ui_lang, "Sync failed").to_string();
                        let synced_lbl = crate::i18n::tr(&ui_lang, "Synced").to_string();
                        move |_| {
                            syncing.set(true);
                            progress_text.set(sync_lbl.clone());
                            let yt = yt.clone();
                            let fail_lbl = fail_lbl.clone();
                            let synced_lbl = synced_lbl.clone();
                            spawn(async move {
                                match crate::playlist_sync::refresh_cloud_subscriptions(&yt, auth).await {
                                    Ok(channels) => {
                                        nav.bump_subs();
                                        progress_text.set(format!("{synced_lbl} {}", channels.len()));
                                    }
                                    Err(e) => {
                                        progress_text.set(format!("{fail_lbl}: {e}"));
                                    }
                                }
                                syncing.set(false);
                            });
                        }
                    },
                    IconRefresh { size: 15 }
                    span { {if syncing() { crate::i18n::tr(&ui_lang, "Syncing...") } else { crate::i18n::tr(&ui_lang, "Sync Subscriptions") }} }
                }
                if cur_source == "youtube" {
                    button {
                        class: "btn btn-primary",
                        disabled: yt_loading(),
                        onclick: {
                            let ctx_refresh = ctx.clone();
                            move |_| {
                                ctx_refresh.yt.clear_page_cache();
                                ctx_refresh.clear_feed_snapshots();
                                last_yt_key.set(None);
                                let n = *yt_reload_tick.peek() + 1;
                                yt_reload_tick.set(n);
                            }
                        },
                        IconRefresh { size: 15 }
                        span { {if yt_loading() { crate::i18n::tr(&ui_lang, "Refreshing...") } else { crate::i18n::tr(&ui_lang, "Refresh") }} }
                    }
                }
            }
        }

        div { class: "chips-row",
            button {
                class: if cur_source == "youtube" { "chip active" } else { "chip" },
                onclick: move |_| source_mode.set("youtube"),
                {crate::i18n::tr(&ui_lang, "YouTube Feed")}
            }
            button {
                class: if cur_source == "manage" { "chip active" } else { "chip" },
                onclick: move |_| source_mode.set("manage"),
                {crate::i18n::tr(&ui_lang, "Manage")}
            }
        }

        {
            let tab_panel_body = rsx! {
                if cur_source == "manage" {
            crate::ui::pages::subs_manager::SubscriptionsManager {}
        } else {
        div { class: "subs-strip",
            button {
                class: if only_unwatched { "subs-strip-chip active" } else { "subs-strip-chip" },
                r#type: "button",
                onclick: move |_| {
                    let cur = *unwatched_only.peek();
                    unwatched_only.set(!cur);
                },
                if only_unwatched {
                    IconCheck { size: 14 }
                }
                span { {crate::i18n::tr(&ui_lang, "Unwatched")} }
            }
            if !strip_channels.is_empty() {
                button {
                    class: if ch_filter.is_none() { "subs-strip-chip active" } else { "subs-strip-chip" },
                    r#type: "button",
                    onclick: move |_| selected_channel.set(None),
                    {format!("{} ({})", crate::i18n::tr(&ui_lang, "All"), strip_channels.len())}
                }
                for sub in strip_channels.into_iter() {
                    {
                        let cid = sub.id.clone();
                        let cname = sub.name.clone();
                        let active = ch_filter.as_ref().is_some_and(|(sid, sname)| {
                            (!cid.is_empty() && sid == &cid) || sname.eq_ignore_ascii_case(&cname)
                        });
                        let init = channel_initial(&cname);
                        rsx! {
                            button {
                                class: if active { "subs-strip-chip active" } else { "subs-strip-chip" },
                                key: "strip-{cid}-{cname}",
                                r#type: "button",
                                onclick: move |_| {
                                    if active {
                                        selected_channel.set(None);
                                    } else {
                                        selected_channel.set(Some((cid.clone(), cname.clone())));
                                    }
                                },
                                if let Some(av) = sub.avatar.as_deref().filter(|s| !s.trim().is_empty()) {
                                    img { class: "avatar-xs", src: "{av}", loading: "lazy", decoding: "async" }
                                } else {
                                    span {
                                        class: "avatar-xs",
                                        style: "display: inline-flex; align-items: center; justify-content: center; font-size: 0.6875rem; font-weight: 700;",
                                        "{init}"
                                    }
                                }
                                span { "{cname}" }
                            }
                        }
                    }
                }
            }
        }

        if let Some(err) = yt_error() {
            div { class: "status-box status-err",
                p { "{err}" }
                button {
                    class: "btn",
                    style: "margin-top: 0.625rem;",
                    onclick: {
                        let ctx_retry = ctx.clone();
                        move |_| {
                            ctx_retry.yt.clear_page_cache();
                            ctx_retry.clear_feed_snapshots();
                            last_yt_key.set(None);
                            let n = *yt_reload_tick.peek() + 1;
                            yt_reload_tick.set(n);
                        }
                    },
                    {crate::i18n::tr(&ui_lang, "Retry")}
                }
            }
        } else if yt_loading() {
            crate::ui::cards::VideoSkeletonGrid { count: 8 }
        } else {
            if visible_yt.is_empty() {
                if !raw_yt.is_empty() && (settings.hide_shorts || only_unwatched || ch_filter.is_some()) {
                    div { class: "status-box",
                        {crate::i18n::tr(&ui_lang, "No videos match the active filters.")}
                    }
                } else {
                    div { class: "status-box", {crate::i18n::tr(&ui_lang, "No videos available.")} }
                }
            } else {
                div { class: "video-grid",
                    for v in visible_yt.into_iter() {
                        VideoCard {
                            key: "{v.id}",
                            video: v,
                            on_open: move |vid: VideoItem| {
                                if vid.is_short {
                                    nav.navigate(Route::Shorts { video_id: Some(vid.id) });
                                } else {
                                    nav.navigate(Route::watch(vid.id, None));
                                }
                            },
                            on_channel: move |cid: String| nav.navigate(Route::Channel { channel_id: cid }),
                        }
                    }
                }
            }

            if let Some(err) = yt_more_error() {
                div { class: "status-box status-err", "{err}" }
            }

            if let Some(tok) = yt_cont() {
                if settings.infinite_scroll
                    && !yt_loading()
                    && !yt_loading_more()
                    && yt_more_error().is_none()
                    && raw_yt.len() < MAX_SUBS_ITEMS
                {
                    div { id: "yt-inf-subs", class: "infinite-sentinel" }
                }
                div { class: "center-actions",
                    button {
                        class: "btn",
                        disabled: yt_loading_more(),
                        onclick: {
                            let mut btn_load = run_yt_load_more.clone();
                            move |_| {
                                inf_triggered.set(Some(tok.clone()));
                                btn_load(tok.clone());
                            }
                        },
                        if yt_loading_more() {
                            {crate::i18n::tr(&ui_lang, "Loading...")}
                        } else if yt_more_error().is_some() {
                            {crate::i18n::tr(&ui_lang, "Retry")}
                        } else {
                            {crate::i18n::tr(&ui_lang, "Load more")}
                        }
                    }
                }
            }
        }
        }
            };
            rsx! {
                for (tk, body) in std::iter::once((cur_source, tab_panel_body)) {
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
