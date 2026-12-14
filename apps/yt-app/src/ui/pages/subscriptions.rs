use crate::state::{AppContext, AuthState, NavState, Route};
use crate::ui::cards::VideoCard;
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::collections::{HashMap, HashSet};
use yt_core::json::relative_from_ts;
use yt_core::{Item, VideoItem};
use yt_store::{feed, is_filtered};

fn channel_initial(name: &str) -> String {
    name.trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "C".to_string())
}

fn is_unwatched(video_id: &str, progress_map: &HashMap<String, (f64, f64)>) -> bool {
    match progress_map.get(video_id) {
        Some(&(pos, dur)) if dur > 0.0 => (pos / dur) < 0.9,
        _ => true,
    }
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
    let auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();

    let initial_signed = *auth.signed_in.peek();
    let initial_ver = *auth.version.peek();
    let (init_feed, init_ts) = feed::cached_feed(&ctx.store);

    let mut source_mode = use_signal(move || if initial_signed { "youtube" } else { "local" });
    let mut subs = use_signal(|| ctx.store.subscriptions());
    let mut feed_items = use_signal(|| init_feed);
    let mut last_fetched = use_signal(|| init_ts);
    let mut refreshing = use_signal(|| false);
    let mut syncing = use_signal(|| false);
    let mut progress_text = use_signal(String::new);
    let mut selected_channel = use_signal(|| None::<(String, String)>);
    let mut unwatched_only = use_signal(|| false);
    let mut auto_refreshed_local = use_signal(|| false);

    let mut yt_items = use_signal(Vec::<VideoItem>::new);
    let mut yt_cont = use_signal(|| None::<String>);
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

    let mut prev_signed = use_signal(|| initial_signed);
    let mut prev_ver = use_signal(|| initial_ver);
    let mut prev_subs_ver = use_signal(|| *nav.subs_ver.peek());
    let mut last_yt_key = use_signal(|| None::<(u64, u64)>);

    let ctx_subs = ctx.clone();
    use_effect(move || {
        let sver = *nav.subs_ver.read();
        if sver != *prev_subs_ver.peek() {
            prev_subs_ver.set(sver);
            subs.set(ctx_subs.store.subscriptions());
            let (cached, ts) = feed::cached_feed(&ctx_subs.store);
            feed_items.set(cached);
            last_fetched.set(ts);
        }
    });

    let ctx_yt = ctx.clone();
    use_effect(move || {
        let signed = *auth.signed_in.read();
        let ver = *auth.version.read();
        let tick = *yt_reload_tick.read();

        if signed != *prev_signed.peek() || ver != *prev_ver.peek() {
            prev_signed.set(signed);
            prev_ver.set(ver);
            if signed {
                source_mode.set("youtube");
            } else {
                source_mode.set("local");
            }
        } else if !signed && *source_mode.peek() == "youtube" {
            source_mode.set("local");
        }

        if source_mode() != "youtube" || !signed {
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
        spawn(async move {
            match yt.subscriptions_feed().await {
                Ok(page) => {
                    if *yt_seq.peek() == seq {
                        let videos: Vec<VideoItem> = page
                            .items
                            .into_iter()
                            .filter_map(|it| match it {
                                Item::Video(v) => Some(v),
                                _ => None,
                            })
                            .collect();
                        yt_items.set(videos);
                        yt_cont.set(page.continuation);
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

    let ctx_auto = ctx.clone();
    use_effect(move || {
        let signed = *auth.signed_in.read();
        let mode = source_mode();
        let in_local = mode == "local" || !signed;
        let has_subs = !subs.read().is_empty();
        let no_videos = feed_items.read().is_empty();
        if !in_local || !has_subs || !no_videos || *refreshing.peek() || *auto_refreshed_local.peek()
        {
            return;
        }
        auto_refreshed_local.set(true);
        refreshing.set(true);
        let init_lang = nav.settings.peek().ui_language.clone();
        progress_text.set(crate::i18n::tr(&init_lang, "Refreshing...").into());
        let store = ctx_auto.store.clone();
        let yt = ctx_auto.yt.clone();
        let services = ctx_auto.services.clone();
        let include_shorts = !nav.settings.peek().hide_shorts;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(usize, usize)>();

        spawn(async move {
            while let Some((done, total)) = rx.recv().await {
                progress_text.set(format!("{done}/{total}"));
            }
        });

        spawn(async move {
            let (updated, failed) = feed::refresh_feed(
                &store,
                &yt,
                &services,
                include_shorts,
                false,
                move |done, total| {
                    let _ = tx.send((done, total));
                },
            )
            .await;
            subs.set(store.subscriptions());
            feed_items.set(updated);
            last_fetched.set(feed::cached_feed(&store).1);
            refreshing.set(false);
            if failed > 0 {
                progress_text.set(format!("{failed} {}", crate::i18n::tr(&init_lang, "channel(s) failed")));
            } else {
                progress_text.set(String::new());
            }
        });
    });

    let run_yt_load_more = {
        let yt = ctx.yt.clone();
        move |token: String| {
            if *yt_loading_more.peek() {
                return;
            }
            let seq = *yt_seq.peek();
            yt_loading_more.set(true);
            yt_more_error.set(None);
            let yt = yt.clone();
            spawn(async move {
                let res = yt.authed_browse_continue(&token).await;
                if *yt_seq.peek() == seq {
                    match res {
                        Ok(page) => {
                            let mut existing = yt_items.write();
                            let mut seen: HashSet<String> =
                                existing.iter().map(|v| v.id.clone()).collect();
                            for it in page.items {
                                if let Item::Video(v) = it
                                    && seen.insert(v.id.clone())
                                {
                                    existing.push(v);
                                }
                            }
                            yt_cont.set(page.continuation);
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
        let next_ep = *inf_epoch.peek() + 1;
        inf_epoch.set(next_ep);

        if !enabled || !signed || !is_yt || is_loading || is_loading_more || has_err {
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
    let progress_map = ctx.store.progress_map();
    let settings = nav.settings.read().clone();
    let ui_lang = settings.ui_language.clone();
    let subs_list = subs.read().clone();
    let ch_filter = selected_channel();
    let only_unwatched = unwatched_only();

    let raw_yt = yt_items.read().clone();
    let strip_channels: Vec<StripChannel> = if cur_source == "youtube" && signed_in {
        let mut seen = HashSet::new();
        let mut merged = Vec::new();
        for s in &subs_list {
            let key = if !s.channel_id.is_empty() {
                s.channel_id.clone()
            } else {
                s.name.to_lowercase()
            };
            if !key.is_empty() && seen.insert(key) {
                merged.push(StripChannel {
                    id: s.channel_id.clone(),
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
    } else if !subs_list.is_empty() {
        subs_list
            .iter()
            .map(|s| StripChannel {
                id: s.channel_id.clone(),
                name: s.name.clone(),
                avatar: s.avatar.clone(),
            })
            .collect()
    } else {
        Vec::new()
    };

    let visible_local: Vec<VideoItem> = feed_items
        .read()
        .iter()
        .filter(|v| !is_filtered(v, &settings))
        .filter(|v| matches_channel_filter(v, &ch_filter))
        .filter(|v| !only_unwatched || is_unwatched(&v.id, &progress_map))
        .cloned()
        .collect();

    let visible_yt: Vec<VideoItem> = raw_yt
        .iter()
        .filter(|v| !is_filtered(v, &settings))
        .filter(|v| matches_channel_filter(v, &ch_filter))
        .filter(|v| !only_unwatched || is_unwatched(&v.id, &progress_map))
        .cloned()
        .collect();

    rsx! {
        div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 14px;",
            div { class: "row-gap",
                h1 { style: "font-size: 20px; font-weight: 700;", {crate::i18n::tr(&ui_lang, "Subscriptions")} }
                if (cur_source == "local" || !signed_in) && let Some(ts) = last_fetched() {
                    span { class: "card-sub", {format!("{} {}", crate::i18n::tr(&ui_lang, "Updated"), relative_from_ts(ts))} }
                }
            }
            div { class: "row-gap",
                if !progress_text().is_empty() {
                    span { class: "card-sub", "{progress_text()}" }
                }
                button {
                    class: if cur_source == "manage" { "btn btn-primary" } else { "btn" },
                    onclick: move |_| {
                        if *source_mode.peek() == "manage" {
                            source_mode.set(if signed_in { "youtube" } else { "local" });
                        } else {
                            source_mode.set("manage");
                        }
                    },
                    IconShield { size: 15 }
                    span { {crate::i18n::tr(&ui_lang, "Manage")} }
                }
                if signed_in {
                    button {
                        class: "btn",
                        disabled: syncing(),
                        onclick: {
                            let store = ctx.store.clone();
                            let yt = ctx.yt.clone();
                            let sync_lbl = crate::i18n::tr(&ui_lang, "Syncing...").to_string();
                            let fail_lbl = crate::i18n::tr(&ui_lang, "Sync failed").to_string();
                            let synced_lbl = crate::i18n::tr(&ui_lang, "Synced").to_string();
                            move |_| {
                                syncing.set(true);
                                progress_text.set(sync_lbl.clone());
                                let store = store.clone();
                                let yt = yt.clone();
                                let fail_lbl = fail_lbl.clone();
                                let synced_lbl = synced_lbl.clone();
                                spawn(async move {
                                    match yt.subscribed_channels().await {
                                        Ok(channels) => {
                                            let total = channels.len();
                                            let summary = if yt.has_web_auth() && !channels.is_empty() {
                                                let (added, removed) =
                                                    store.reconcile_remote_subscriptions(&channels);
                                                if removed > 0 {
                                                    format!("{synced_lbl} {total} (+{added}/-{removed})")
                                                } else {
                                                    format!("{synced_lbl} {total} (+{added})")
                                                }
                                            } else {
                                                let added = store.merge_remote_subscriptions(&channels);
                                                format!("{synced_lbl} {total} (+{added})")
                                            };
                                            subs.set(store.subscriptions());
                                            nav.bump_subs();
                                            progress_text.set(summary);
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
                }
                if cur_source == "youtube" && signed_in {
                    button {
                        class: "btn btn-primary",
                        disabled: yt_loading(),
                        onclick: move |_| {
                            last_yt_key.set(None);
                            let n = *yt_reload_tick.peek() + 1;
                            yt_reload_tick.set(n);
                        },
                        IconRefresh { size: 15 }
                        span { {if yt_loading() { crate::i18n::tr(&ui_lang, "Refreshing...") } else { crate::i18n::tr(&ui_lang, "Refresh") }} }
                    }
                } else if cur_source != "manage" {
                    button {
                        class: "btn btn-primary",
                        disabled: refreshing() || subs_list.is_empty(),
                        onclick: {
                            let ctx = ctx.clone();
                            let ref_lbl = crate::i18n::tr(&ui_lang, "Refreshing...").to_string();
                            let fail_suffix = crate::i18n::tr(&ui_lang, "channel(s) failed").to_string();
                            move |_| {
                                refreshing.set(true);
                                progress_text.set(ref_lbl.clone());
                                let store = ctx.store.clone();
                                let yt = ctx.yt.clone();
                                let services = ctx.services.clone();
                                let include_shorts = !nav.settings.peek().hide_shorts;
                                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(usize, usize)>();
                                let fail_suffix = fail_suffix.clone();

                                spawn(async move {
                                    while let Some((done, total)) = rx.recv().await {
                                        progress_text.set(format!("{done}/{total}"));
                                    }
                                });

                                spawn(async move {
                                    let (updated, failed) = feed::refresh_feed(
                                        &store,
                                        &yt,
                                        &services,
                                        include_shorts,
                                        true,
                                        move |done, total| {
                                            let _ = tx.send((done, total));
                                        },
                                    )
                                    .await;
                                    subs.set(store.subscriptions());
                                    feed_items.set(updated);
                                    last_fetched.set(feed::cached_feed(&store).1);
                                    refreshing.set(false);
                                    if failed > 0 {
                                        progress_text.set(format!("{failed} {fail_suffix}"));
                                    } else {
                                        progress_text.set(String::new());
                                    }
                                });
                            }
                        },
                        IconRefresh { size: 15 }
                        span { {if refreshing() { crate::i18n::tr(&ui_lang, "Refreshing...") } else { crate::i18n::tr(&ui_lang, "Refresh feed") }} }
                    }
                }
            }
        }

        div { class: "chips-row",
            if signed_in {
                button {
                    class: if cur_source == "youtube" { "chip active" } else { "chip" },
                    onclick: move |_| source_mode.set("youtube"),
                    {crate::i18n::tr(&ui_lang, "YouTube Feed")}
                }
                button {
                    class: if cur_source == "local" { "chip active" } else { "chip" },
                    onclick: move |_| source_mode.set("local"),
                    {crate::i18n::tr(&ui_lang, "Local Feed")}
                }
            } else {
                button {
                    class: if cur_source == "local" { "chip active" } else { "chip" },
                    onclick: move |_| source_mode.set("local"),
                    {crate::i18n::tr(&ui_lang, "Local Feed")}
                }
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
                                    img { class: "avatar-xs", src: "{av}", loading: "lazy" }
                                } else {
                                    span {
                                        class: "avatar-xs",
                                        style: "display: inline-flex; align-items: center; justify-content: center; font-size: 11px; font-weight: 700;",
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

        if cur_source == "youtube" && signed_in {
            if let Some(err) = yt_error() {
                div { class: "status-box status-err",
                    p { "{err}" }
                    button {
                        class: "btn",
                        style: "margin-top: 10px;",
                        onclick: move |_| {
                            last_yt_key.set(None);
                            let n = *yt_reload_tick.peek() + 1;
                            yt_reload_tick.set(n);
                        },
                        {crate::i18n::tr(&ui_lang, "Retry")}
                    }
                }
            } else if yt_loading() {
                div { class: "status-box", {crate::i18n::tr(&ui_lang, "Loading...")} }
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
                            {
                                let prog = progress_map.get(&v.id).copied();
                                rsx! {
                                    VideoCard {
                                        key: "{v.id}",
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
                                }
                            }
                        }
                    }
                }

                if let Some(err) = yt_more_error() {
                    div { class: "status-box status-err", "{err}" }
                }

                if let Some(tok) = yt_cont() {
                    if settings.infinite_scroll && !yt_loading() && !yt_loading_more() && yt_more_error().is_none() {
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
        } else if subs_list.is_empty() {
            div { class: "status-box", {crate::i18n::tr(&ui_lang, "No subscribed channels yet.")} }
        } else if feed_items.read().is_empty() {
            div { class: "status-box",
                if refreshing() { {crate::i18n::tr(&ui_lang, "Refreshing...")} } else { {crate::i18n::tr(&ui_lang, "Click Refresh feed to load recent uploads.")} }
            }
        } else if visible_local.is_empty() {
            div { class: "status-box",
                {crate::i18n::tr(&ui_lang, "No uploads match the active filters.")}
            }
        } else {
            div { class: "video-grid",
                for v in visible_local.into_iter() {
                    {
                        let prog = progress_map.get(&v.id).copied();
                        rsx! {
                            VideoCard {
                                key: "{v.id}",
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
