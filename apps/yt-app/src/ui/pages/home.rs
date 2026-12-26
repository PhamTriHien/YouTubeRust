use crate::state::{AppContext, AuthState, FeedSnapshot, NavState, Route};
use crate::ui::cards::{PlaylistCard, ShortCard, VideoCard};
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::collections::HashSet;
use yt_core::{Item, VideoItem, explore_categories};
use yt_store::is_filtered;

const TAB_YT_HOME: &str = "__yt_home__";
const MAX_FEED_ITEMS: usize = 240;

fn item_dedup_key(it: &Item) -> String {
    match it {
        Item::Video(v) => format!("v:{}", v.id),
        Item::Playlist(p) => format!("p:{}", p.id),
        Item::Channel(c) => format!("c:{}", c.id),
        Item::Post(post) => format!("post:{}", post.id),
    }
}

#[component]
pub fn HomePage() -> Element {
    let ctx = use_context::<AppContext>();
    let auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();

    let categories = explore_categories();
    let initial_signed = *auth.signed_in.peek();
    let initial_ver = *auth.version.peek();
    let initial_home_tick = *nav.home_refresh_tick.peek();
    let initial_snap = ctx
        .get_feed_snapshot("home", initial_ver)
        .filter(|s| !s.items.is_empty());

    let mut selected_tab = use_signal(|| {
        initial_snap
            .as_ref()
            .map(|s| s.selected_tab.clone())
            .unwrap_or_else(|| TAB_YT_HOME.to_string())
    });
    let mut selected_chip = use_signal(|| initial_snap.as_ref().and_then(|s| s.selected_chip.clone()));
    let mut active_chip_title = use_signal(|| {
        initial_snap
            .as_ref()
            .and_then(|s| s.active_chip_title.clone())
    });
    let mut home_chips = use_signal(|| {
        initial_snap
            .as_ref()
            .map(|s| s.home_chips.clone())
            .unwrap_or_default()
    });
    let mut items = use_signal(|| {
        initial_snap
            .as_ref()
            .map(|s| s.items.clone())
            .unwrap_or_default()
    });
    let mut continuation = use_signal(|| initial_snap.as_ref().and_then(|s| s.continuation.clone()));
    let mut loading = use_signal(|| false);
    let mut loading_more = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut load_more_error = use_signal(|| None::<String>);
    let mut reload_tick = use_signal(|| 0u64);
    let mut anon_home_fallback = use_signal(|| false);

    let mut prev_signed = use_signal(|| initial_signed);
    let mut prev_auth_ver = use_signal(|| initial_ver);
    let mut prev_home_tick = use_signal(|| initial_home_tick);
    let mut load_seq = use_signal(|| 0u64);
    let mut inf_epoch = use_signal(|| 0u64);
    let mut inf_triggered = use_signal(|| None::<String>);
    let mut last_fetch = use_signal(|| {
        initial_snap.as_ref().map(|s| {
            (
                s.selected_tab.clone(),
                s.selected_chip.clone(),
                initial_signed,
                initial_ver,
                0u64,
                initial_home_tick,
            )
        })
    });

    use_drop(|| {
        crate::ui::shell::stop_infinite_observer("yt-inf-home");
    });

    let ctx_load = ctx.clone();
    use_effect(move || {
        let signed = *auth.signed_in.read();
        let auth_ver = *auth.version.read();
        let tick = *reload_tick.read();
        let home_tick = *nav.home_refresh_tick.read();
        if home_tick != *prev_home_tick.peek() {
            prev_home_tick.set(home_tick);
            ctx_load.yt.clear_page_cache();
            ctx_load.clear_feed_snapshots();
        }
        let was_signed = *prev_signed.peek();
        let prev_ver = *prev_auth_ver.peek();

        let mut tab = selected_tab.cloned();
        let mut chip = selected_chip.cloned();

        if signed != was_signed || auth_ver != prev_ver {
            prev_signed.set(signed);
            prev_auth_ver.set(auth_ver);
            anon_home_fallback.set(false);
            tab = TAB_YT_HOME.to_string();
            chip = None;
            if *selected_tab.peek() != TAB_YT_HOME {
                selected_tab.set(TAB_YT_HOME.to_string());
            }
            if selected_chip.peek().is_some() {
                selected_chip.set(None);
            }
            if active_chip_title.peek().is_some() {
                active_chip_title.set(None);
            }
            home_chips.set(Vec::new());
        }

        let key = (tab.clone(), chip.clone(), signed, auth_ver, tick, home_tick);
        if last_fetch.peek().as_ref() == Some(&key) {
            return;
        }
        last_fetch.set(Some(key));

        let seq = *load_seq.peek() + 1;
        load_seq.set(seq);
        loading.set(true);
        loading_more.set(false);
        error.set(None);
        load_more_error.set(None);
        items.set(Vec::new());
        continuation.set(None);
        inf_triggered.set(None);
        if tab != TAB_YT_HOME {
            home_chips.set(Vec::new());
        }

        let yt = ctx_load.yt.clone();
        let ctx_save = ctx_load.clone();
        spawn(async move {
            if tab == TAB_YT_HOME {
                let (c_params, c_cont) = match &chip {
                    Some((p, c)) => (p.as_deref(), c.as_deref()),
                    None => (None, None),
                };
                match yt.home_feed(c_params, c_cont).await {
                    Ok(feed) => {
                        if *load_seq.peek() == seq {
                            if !signed
                                && chip.is_none()
                                && feed.page.items.is_empty()
                                && feed.chips.is_empty()
                            {
                                let fallback = explore_categories()[0].1.to_string();
                                anon_home_fallback.set(true);
                                selected_tab.set(fallback);
                                return;
                            }
                            if !feed.chips.is_empty() {
                                if active_chip_title.peek().is_none()
                                    && let Some(sel) = feed.chips.iter().find(|c| c.selected)
                                {
                                    active_chip_title.set(Some(sel.title.clone()));
                                }
                                home_chips.set(feed.chips);
                            }
                            let mut loaded = feed.page.items;
                            let hit_cap = loaded.len() >= MAX_FEED_ITEMS;
                            loaded.truncate(MAX_FEED_ITEMS);
                            let next_cont = if hit_cap { None } else { feed.page.continuation };
                            if !loaded.is_empty() {
                                ctx_save.put_feed_snapshot(
                                    "home".to_string(),
                                    FeedSnapshot {
                                        auth_ver,
                                        selected_tab: tab.clone(),
                                        active_chip_title: active_chip_title.peek().clone(),
                                        selected_chip: chip.clone(),
                                        home_chips: home_chips.peek().clone(),
                                        items: loaded.clone(),
                                        continuation: next_cont.clone(),
                                        updated_at: std::time::Instant::now(),
                                    },
                                );
                            }
                            items.set(loaded);
                            continuation.set(next_cont);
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
            } else {
                match yt.explore(&tab).await {
                    Ok(page) => {
                        if *load_seq.peek() == seq {
                            let mut loaded = page.items;
                            let hit_cap = loaded.len() >= MAX_FEED_ITEMS;
                            loaded.truncate(MAX_FEED_ITEMS);
                            let next_cont = if hit_cap { None } else { page.continuation };
                            if !loaded.is_empty() {
                                ctx_save.put_feed_snapshot(
                                    "home".to_string(),
                                    FeedSnapshot {
                                        auth_ver,
                                        selected_tab: tab.clone(),
                                        active_chip_title: None,
                                        selected_chip: None,
                                        home_chips: Vec::new(),
                                        items: loaded.clone(),
                                        continuation: next_cont.clone(),
                                        updated_at: std::time::Instant::now(),
                                    },
                                );
                            }
                            items.set(loaded);
                            continuation.set(next_cont);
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
            }
        });
    });

    let run_load_more = {
        let ctx_more = ctx.clone();
        move |token: String, is_yt_home: bool| {
            if *loading_more.peek() {
                return;
            }
            let seq = *load_seq.peek();
            loading_more.set(true);
            load_more_error.set(None);
            let yt = ctx_more.yt.clone();
            let ctx_save = ctx_more.clone();
            spawn(async move {
                let res = if is_yt_home && *auth.signed_in.peek() {
                    yt.authed_browse_continue(&token).await
                } else {
                    yt.browse_continue(&token).await
                };
                if *load_seq.peek() == seq {
                    match res {
                        Ok(page) => {
                            let (snap_items, hit_cap) = {
                                let mut existing = items.write();
                                let mut seen: HashSet<String> =
                                    existing.iter().map(item_dedup_key).collect();
                                for it in page.items {
                                    if existing.len() >= MAX_FEED_ITEMS {
                                        break;
                                    }
                                    if seen.insert(item_dedup_key(&it)) {
                                        existing.push(it);
                                    }
                                }
                                let hit_cap = existing.len() >= MAX_FEED_ITEMS;
                                (existing.clone(), hit_cap)
                            };
                            let next_cont = if hit_cap { None } else { page.continuation };
                            if !snap_items.is_empty() {
                                ctx_save.put_feed_snapshot(
                                    "home".to_string(),
                                    FeedSnapshot {
                                        auth_ver: *auth.version.peek(),
                                        selected_tab: selected_tab.peek().clone(),
                                        active_chip_title: active_chip_title.peek().clone(),
                                        selected_chip: selected_chip.peek().clone(),
                                        home_chips: home_chips.peek().clone(),
                                        items: snap_items,
                                        continuation: next_cont.clone(),
                                        updated_at: std::time::Instant::now(),
                                    },
                                );
                            }
                            continuation.set(next_cont);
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
        let item_count = items.read().len();
        let is_yt_home = selected_tab() == TAB_YT_HOME;
        let next_ep = *inf_epoch.peek() + 1;
        inf_epoch.set(next_ep);

        if !enabled || is_loading || is_loading_more || has_err || item_count >= MAX_FEED_ITEMS {
            crate::ui::shell::stop_infinite_observer("yt-inf-home");
            return;
        }
        let Some(token) = cont else {
            crate::ui::shell::stop_infinite_observer("yt-inf-home");
            return;
        };
        if inf_triggered.peek().as_deref() == Some(token.as_str()) {
            crate::ui::shell::stop_infinite_observer("yt-inf-home");
            return;
        }
        let mut eval = crate::ui::shell::observe_infinite_sentinel("yt-inf-home");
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
                trigger_load(token, is_yt_home);
            }
        });
    });

    let signed_in = *auth.signed_in.read();
    let cur_tab = selected_tab();
    let cur_chip_title = active_chip_title();
    let chips_snapshot = home_chips.read().clone();
    let settings = nav.settings.read().clone();
    let ui_lang = settings.ui_language.clone();
    let total_loaded = items.read().len();
    let filtered_items: Vec<Item> = items
        .read()
        .iter()
        .filter(|it| match it {
            Item::Video(v) => !is_filtered(v, &settings),
            Item::Playlist(_) => true,
            _ => false,
        })
        .cloned()
        .collect();

    let mut main_items = Vec::new();
    let mut shorts_items: Vec<VideoItem> = Vec::new();
    for it in filtered_items {
        match it {
            Item::Video(v) if v.is_short => shorts_items.push(v),
            other => main_items.push(other),
        }
    }

    rsx! {
        div { class: "row-gap", style: "justify-content: space-between; align-items: flex-start; margin-bottom: 0.75rem;",
            div { class: "chips-row", style: "margin-bottom: 0; flex: 1;",
                if signed_in || !anon_home_fallback() {
                    button {
                        class: if cur_tab == TAB_YT_HOME { "chip active" } else { "chip" },
                        onclick: move |_| {
                            selected_tab.set(TAB_YT_HOME.into());
                            selected_chip.set(None);
                            active_chip_title.set(None);
                        },
                        {crate::i18n::tr(&ui_lang, "Home")}
                    }
                }
                for (name, id) in categories.iter() {
                    button {
                        key: "cat-{id}",
                        class: if cur_tab == *id { "chip active" } else { "chip" },
                        onclick: {
                            let cid = (*id).to_string();
                            move |_| {
                                selected_tab.set(cid.clone());
                                selected_chip.set(None);
                                active_chip_title.set(None);
                            }
                        },
                        {crate::i18n::tr(&ui_lang, name)}
                    }
                }
            }
        }

        if cur_tab == TAB_YT_HOME && !chips_snapshot.is_empty() {
            div { class: "chips-row",
                for (cidx, chip) in chips_snapshot.into_iter().enumerate() {
                    {
                        let chip_title = chip.title.clone();
                        let chip_params = chip.params.clone();
                        let chip_cont = chip.continuation.clone();
                        let active = match &cur_chip_title {
                            Some(sel_t) => sel_t == &chip_title,
                            None => chip.selected,
                        };
                        rsx! {
                            button {
                                class: if active { "chip active" } else { "chip" },
                                key: "hc-{cidx}-{chip.title}",
                                onclick: move |_| {
                                    active_chip_title.set(Some(chip_title.clone()));
                                    selected_chip.set(Some((chip_params.clone(), chip_cont.clone())));
                                },
                                "{chip.title}"
                            }
                        }
                    }
                }
            }
        }

        if let Some(err) = error() {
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
                            let n = *reload_tick.peek() + 1;
                            reload_tick.set(n);
                        }
                    },
                    {crate::i18n::tr(&ui_lang, "Retry")}
                }
            }
        } else if loading() {
            crate::ui::cards::VideoSkeletonGrid { count: 12 }
        } else {
            if main_items.is_empty() && shorts_items.is_empty() {
                if total_loaded > 0 && settings.hide_shorts {
                    div { class: "status-box",
                        {crate::i18n::tr(&ui_lang, "All loaded videos are Shorts (hidden by your Hide Shorts setting).")}
                    }
                } else {
                    div { class: "status-box", {crate::i18n::tr(&ui_lang, "No videos available.")} }
                }
            } else {
                if !main_items.is_empty() {
                    div { class: "video-grid",
                        for item in main_items.into_iter() {
                            match item {
                                Item::Video(v) => rsx! {
                                    VideoCard {
                                        key: "v-{v.id}",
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
                                },
                                Item::Playlist(p) => rsx! {
                                    PlaylistCard {
                                        key: "p-{p.id}",
                                        playlist: p,
                                        on_open: move |pid: String| nav.navigate(Route::Playlist { playlist_id: pid }),
                                    }
                                },
                                _ => rsx! {},
                            }
                        }
                    }
                }

                if !shorts_items.is_empty() {
                    div { class: "section-heading-row shorts-shelf-heading",
                        span { style: "color: var(--accent); display: inline-flex; align-items: center;",
                            IconShorts { size: 20 }
                        }
                        h2 { {crate::i18n::tr(&ui_lang, "Shorts")} }
                    }
                    div { class: "shorts-grid",
                        for sv in shorts_items.into_iter() {
                            ShortCard {
                                key: "sh-{sv.id}",
                                video: sv,
                                on_open: move |vid: VideoItem| nav.navigate(Route::Shorts {
                                    video_id: Some(vid.id),
                                }),
                            }
                        }
                    }
                }
            }

            if let Some(err) = load_more_error() {
                div { class: "status-box status-err", "{err}" }
            }

            if let Some(tok) = continuation() {
                if settings.infinite_scroll
                    && !loading()
                    && !loading_more()
                    && load_more_error().is_none()
                    && total_loaded < MAX_FEED_ITEMS
                {
                    div { id: "yt-inf-home", class: "infinite-sentinel" }
                }
                div { class: "center-actions",
                    button {
                        class: "btn",
                        disabled: loading_more(),
                        onclick: {
                            let mut btn_load = run_load_more.clone();
                            let is_yt_home = cur_tab == TAB_YT_HOME;
                            move |_| {
                                inf_triggered.set(Some(tok.clone()));
                                btn_load(tok.clone(), is_yt_home);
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
