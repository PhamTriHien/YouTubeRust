use crate::state::{AppContext, AuthState, FeedSnapshot, NavState, Route};
use crate::ui::cards::{ChannelCard, PlaylistCard, PostCard, ShortCard, VideoCard};
use dioxus::prelude::*;
use std::collections::HashSet;
use yt_core::{ChannelItem, Item, PostItem, SearchFilter, VideoItem};
use yt_store::is_filtered;

const MAX_SEARCH_ITEMS: usize = 240;

fn item_dedup_key(it: &Item) -> String {
    match it {
        Item::Video(v) => format!("v:{}", v.id),
        Item::Channel(c) => format!("c:{}", c.id),
        Item::Playlist(p) => format!("p:{}", p.id),
        Item::Post(post) => format!("post:{}", post.id),
    }
}

enum ResultRun {
    Channels(Vec<ChannelItem>),
    Grid(Vec<Item>),
    Shorts(Vec<VideoItem>),
    Posts(Vec<PostItem>),
}

#[component]
pub fn SearchPage(query: String, initial_filter: SearchFilter) -> Element {
    let ctx = use_context::<AppContext>();
    let auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();

    let mut prop_query = use_signal(|| query.clone());
    let mut prop_initial_filter = use_signal(|| initial_filter);
    let mut filter = use_signal(|| initial_filter);
    let mut search_region = use_signal(|| nav.settings.peek().region.clone());

    if *prop_query.peek() != query {
        prop_query.set(query.clone());
    }
    if *prop_initial_filter.peek() != initial_filter {
        prop_initial_filter.set(initial_filter);
        filter.set(initial_filter);
    }

    let initial_auth_ver = *auth.version.peek();
    let initial_reg = search_region.peek().clone();
    let initial_snap_key = format!("search:{}:{}", query.trim(), initial_reg);
    let initial_filter_key = format!("{initial_filter:?}");
    let initial_snap = ctx
        .get_feed_snapshot(&initial_snap_key, initial_auth_ver)
        .filter(|s| !s.items.is_empty() && s.selected_tab == initial_filter_key);

    let mut items = use_signal(|| {
        initial_snap
            .as_ref()
            .map(|s| s.items.clone())
            .unwrap_or_default()
    });
    let mut spelling_correction = use_signal(|| {
        initial_snap
            .as_ref()
            .and_then(|s| s.active_chip_title.clone())
    });
    let mut continuation = use_signal(|| initial_snap.as_ref().and_then(|s| s.continuation.clone()));
    let mut loading = use_signal(|| false);
    let mut loading_more = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut load_more_error = use_signal(|| None::<String>);
    let mut load_seq = use_signal(|| 0u64);
    let mut reload_tick = use_signal(|| 0u64);
    let mut inf_epoch = use_signal(|| 0u64);
    let mut inf_triggered = use_signal(|| None::<String>);
    let mut last_fetch = use_signal(|| {
        initial_snap.as_ref().map(|_| {
            (
                query.clone(),
                initial_filter,
                initial_reg,
                initial_auth_ver,
                0u64,
            )
        })
    });

    use_drop(|| {
        crate::ui::shell::stop_infinite_observer("yt-inf-search");
    });

    let ctx_effect = ctx.clone();
    use_effect(move || {
        let q = prop_query();
        let f = filter();
        let reg = search_region();
        let auth_ver = *auth.version.read();
        let tick = *reload_tick.read();
        let key = (q.clone(), f, reg.clone(), auth_ver, tick);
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
        spelling_correction.set(None);
        continuation.set(None);
        inf_triggered.set(None);

        let yt = ctx_effect.yt.clone();
        let ctx_save = ctx_effect.clone();
        spawn(async move {
            match yt.search_in_region(&q, &f, &reg).await {
                Ok(page) => {
                    if *load_seq.peek() == seq {
                        let mut loaded = page.items;
                        let hit_cap = loaded.len() >= MAX_SEARCH_ITEMS;
                        loaded.truncate(MAX_SEARCH_ITEMS);
                        let next_cont = if hit_cap { None } else { page.continuation };
                        if !loaded.is_empty() {
                            ctx_save.put_feed_snapshot(
                                format!("search:{}:{}", q.trim(), reg),
                                FeedSnapshot {
                                    auth_ver,
                                    selected_tab: format!("{f:?}"),
                                    active_chip_title: page.spelling_correction.clone(),
                                    selected_chip: None,
                                    home_chips: Vec::new(),
                                    items: loaded.clone(),
                                    continuation: next_cont.clone(),
                                    updated_at: std::time::Instant::now(),
                                },
                            );
                        }
                        items.set(loaded);
                        spelling_correction.set(page.spelling_correction);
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
        });
    });

    let run_load_more = {
        let ctx_more = ctx.clone();
        move |token: String| {
            if *loading_more.peek() {
                return;
            }
            let seq = *load_seq.peek();
            loading_more.set(true);
            load_more_error.set(None);
            let yt = ctx_more.yt.clone();
            let ctx_save = ctx_more.clone();
            spawn(async move {
                let res = yt.search_continue(&token).await;
                if *load_seq.peek() == seq {
                    match res {
                        Ok(page) => {
                            let (snap_items, hit_cap) = {
                                let mut existing = items.write();
                                let mut seen: HashSet<String> =
                                    existing.iter().map(item_dedup_key).collect();
                                for it in page.items {
                                    if existing.len() >= MAX_SEARCH_ITEMS {
                                        break;
                                    }
                                    if seen.insert(item_dedup_key(&it)) {
                                        existing.push(it);
                                    }
                                }
                                let hit_cap = existing.len() >= MAX_SEARCH_ITEMS;
                                (existing.clone(), hit_cap)
                            };
                            let next_cont = if hit_cap { None } else { page.continuation };
                            if !snap_items.is_empty() {
                                let snap_key = format!(
                                    "search:{}:{}",
                                    prop_query.peek().trim(),
                                    search_region.peek()
                                );
                                ctx_save.put_feed_snapshot(
                                    snap_key,
                                    FeedSnapshot {
                                        auth_ver: *auth.version.peek(),
                                        selected_tab: format!("{:?}", *filter.peek()),
                                        active_chip_title: spelling_correction.peek().clone(),
                                        selected_chip: None,
                                        home_chips: Vec::new(),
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
        let next_ep = *inf_epoch.peek() + 1;
        inf_epoch.set(next_ep);

        if !enabled || is_loading || is_loading_more || has_err || item_count >= MAX_SEARCH_ITEMS {
            crate::ui::shell::stop_infinite_observer("yt-inf-search");
            return;
        }
        let Some(token) = cont else {
            crate::ui::shell::stop_infinite_observer("yt-inf-search");
            return;
        };
        if inf_triggered.peek().as_deref() == Some(token.as_str()) {
            crate::ui::shell::stop_infinite_observer("yt-inf-search");
            return;
        }
        let mut eval = crate::ui::shell::observe_infinite_sentinel("yt-inf-search");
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

    let apply_filter = move |next: SearchFilter| {
        let q_match = prop_query.peek().clone();
        filter.set(next);
        let idx = *nav.index.peek();
        let mut hist = nav.history.write();
        if let Some(Route::Search {
            query: hq,
            filter: hf,
        }) = hist.get_mut(idx)
            && *hq == q_match
        {
            *hf = next;
        }
    };

    let mut on_sort = apply_filter;
    let mut on_date = apply_filter;
    let mut on_kind = apply_filter;
    let mut on_duration = apply_filter;
    let mut on_hd = apply_filter;
    let mut on_4k = apply_filter;
    let mut on_hdr = apply_filter;
    let mut on_live = apply_filter;
    let mut on_subs = apply_filter;
    let mut on_cc = apply_filter;
    let mut on_reset = apply_filter;

    let cur_filter = filter();
    let video_filters_disabled = matches!(cur_filter.kind, 2 | 3);
    let settings = nav.settings.read().clone();
    let default_region = settings.region.clone();
    let ui_lang = settings.ui_language.clone();
    let raw_items = items.read().clone();

    let mut runs: Vec<ResultRun> = Vec::new();
    let mut visible_count = 0usize;
    for it in raw_items.iter() {
        match it {
            Item::Video(v) if is_filtered(v, &settings) => continue,
            Item::Video(v) if v.is_short => {
                visible_count += 1;
                if let Some(ResultRun::Shorts(list)) = runs.last_mut() {
                    list.push(v.clone());
                } else {
                    runs.push(ResultRun::Shorts(vec![v.clone()]));
                }
            }
            Item::Video(_) | Item::Playlist(_) => {
                visible_count += 1;
                if let Some(ResultRun::Grid(list)) = runs.last_mut() {
                    list.push(it.clone());
                } else {
                    runs.push(ResultRun::Grid(vec![it.clone()]));
                }
            }
            Item::Channel(c) => {
                visible_count += 1;
                if let Some(ResultRun::Channels(list)) = runs.last_mut() {
                    list.push(c.clone());
                } else {
                    runs.push(ResultRun::Channels(vec![c.clone()]));
                }
            }
            Item::Post(p) => {
                visible_count += 1;
                if let Some(ResultRun::Posts(list)) = runs.last_mut() {
                    list.push(p.clone());
                } else {
                    runs.push(ResultRun::Posts(vec![p.clone()]));
                }
            }
        }
    }

    let has_visible = visible_count > 0;

    rsx! {
        div { style: "display: flex; flex-direction: column; gap: 0.5rem; margin-bottom: 0.875rem;",
            div { class: "row-gap",
                select {
                    class: "select-ctrl",
                    value: "{cur_filter.sort}",
                    onchange: move |e| {
                        let mut next = *filter.peek();
                        next.sort = e.value().parse::<u8>().unwrap_or(0);
                        on_sort(next);
                    },
                    option { value: "0", selected: cur_filter.sort == 0, {crate::i18n::tr(&ui_lang, "Sort: Relevance")} }
                    option { value: "2", selected: cur_filter.sort == 2, {crate::i18n::tr(&ui_lang, "Sort: Upload date")} }
                    option { value: "3", selected: cur_filter.sort == 3, {crate::i18n::tr(&ui_lang, "Sort: View count")} }
                    option { value: "1", selected: cur_filter.sort == 1, {crate::i18n::tr(&ui_lang, "Sort: Rating")} }
                }
                select {
                    class: "select-ctrl",
                    disabled: video_filters_disabled,
                    value: "{cur_filter.date}",
                    onchange: move |e| {
                        let mut next = *filter.peek();
                        next.date = e.value().parse::<u8>().unwrap_or(0);
                        on_date(next);
                    },
                    option { value: "0", selected: cur_filter.date == 0, {crate::i18n::tr(&ui_lang, "Date: Any time")} }
                    option { value: "1", selected: cur_filter.date == 1, {crate::i18n::tr(&ui_lang, "Last hour")} }
                    option { value: "2", selected: cur_filter.date == 2, {crate::i18n::tr(&ui_lang, "Today")} }
                    option { value: "3", selected: cur_filter.date == 3, {crate::i18n::tr(&ui_lang, "This week")} }
                    option { value: "4", selected: cur_filter.date == 4, {crate::i18n::tr(&ui_lang, "This month")} }
                    option { value: "5", selected: cur_filter.date == 5, {crate::i18n::tr(&ui_lang, "This year")} }
                }
                select {
                    class: "select-ctrl",
                    value: "{cur_filter.kind}",
                    onchange: move |e| {
                        let mut next = *filter.peek();
                        next.kind = e.value().parse::<u8>().unwrap_or(0);
                        if matches!(next.kind, 2 | 3) {
                            next.date = 0;
                            next.duration = 0;
                            next.hd = false;
                            next.four_k = false;
                            next.hdr = false;
                            next.live = false;
                            next.subtitles = false;
                            next.creative_commons = false;
                        }
                        on_kind(next);
                    },
                    option { value: "0", selected: cur_filter.kind == 0, {crate::i18n::tr(&ui_lang, "Type: All")} }
                    option { value: "1", selected: cur_filter.kind == 1, {crate::i18n::tr(&ui_lang, "Videos")} }
                    option { value: "2", selected: cur_filter.kind == 2, {crate::i18n::tr(&ui_lang, "Channels")} }
                    option { value: "3", selected: cur_filter.kind == 3, {crate::i18n::tr(&ui_lang, "Playlists")} }
                    option { value: "4", selected: cur_filter.kind == 4, {crate::i18n::tr(&ui_lang, "Movies")} }
                }
                select {
                    class: "select-ctrl",
                    disabled: video_filters_disabled,
                    value: "{cur_filter.duration}",
                    onchange: move |e| {
                        let mut next = *filter.peek();
                        next.duration = e.value().parse::<u8>().unwrap_or(0);
                        on_duration(next);
                    },
                    option { value: "0", selected: cur_filter.duration == 0, {crate::i18n::tr(&ui_lang, "Duration: Any")} }
                    option { value: "1", selected: cur_filter.duration == 1, {crate::i18n::tr(&ui_lang, "Under 4 min")} }
                    option { value: "3", selected: cur_filter.duration == 3, {crate::i18n::tr(&ui_lang, "4 - 20 min")} }
                    option { value: "2", selected: cur_filter.duration == 2, {crate::i18n::tr(&ui_lang, "Over 20 min")} }
                }
                select {
                    class: "select-ctrl",
                    value: "{search_region()}",
                    onchange: move |e| search_region.set(e.value()),
                    option {
                        value: yt_core::REGION_ALL,
                        selected: search_region() == yt_core::REGION_ALL,
                        {crate::i18n::tr(&ui_lang, "Region: All regions")}
                    }
                    for &(code, label) in yt_core::WORLD_REGIONS.iter().skip(1) {
                        option {
                            value: "{code}",
                            selected: search_region() == code,
                            "{code} — {label}"
                        }
                    }
                }
                if !cur_filter.is_default() || search_region() != default_region {
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: {
                            let default_reg = default_region.clone();
                            move |_| {
                                on_reset(SearchFilter::default());
                                search_region.set(default_reg.clone());
                            }
                        },
                        {crate::i18n::tr(&ui_lang, "Reset filters")}
                    }
                }
            }

            if !video_filters_disabled {
                div { class: "chips-row", style: "margin-bottom: 0;",
                    button {
                        class: if cur_filter.hd { "chip active" } else { "chip" },
                        r#type: "button",
                        onclick: move |_| {
                            let mut next = *filter.peek();
                            next.hd = !next.hd;
                            on_hd(next);
                        },
                        "HD"
                    }
                    button {
                        class: if cur_filter.four_k { "chip active" } else { "chip" },
                        r#type: "button",
                        onclick: move |_| {
                            let mut next = *filter.peek();
                            next.four_k = !next.four_k;
                            on_4k(next);
                        },
                        "4K"
                    }
                    button {
                        class: if cur_filter.hdr { "chip active" } else { "chip" },
                        r#type: "button",
                        onclick: move |_| {
                            let mut next = *filter.peek();
                            next.hdr = !next.hdr;
                            on_hdr(next);
                        },
                        {crate::i18n::tr(&ui_lang, "HDR")}
                    }
                    button {
                        class: if cur_filter.live { "chip active" } else { "chip" },
                        r#type: "button",
                        onclick: move |_| {
                            let mut next = *filter.peek();
                            next.live = !next.live;
                            on_live(next);
                        },
                        {crate::i18n::tr(&ui_lang, "Live")}
                    }
                    button {
                        class: if cur_filter.subtitles { "chip active" } else { "chip" },
                        r#type: "button",
                        onclick: move |_| {
                            let mut next = *filter.peek();
                            next.subtitles = !next.subtitles;
                            on_subs(next);
                        },
                        {crate::i18n::tr(&ui_lang, "Subtitles")}
                    }
                    button {
                        class: if cur_filter.creative_commons { "chip active" } else { "chip" },
                        r#type: "button",
                        onclick: move |_| {
                            let mut next = *filter.peek();
                            next.creative_commons = !next.creative_commons;
                            on_cc(next);
                        },
                        {crate::i18n::tr(&ui_lang, "Creative Commons")}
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
                            ctx_retry.clear_feed_snapshots();
                            let n = *reload_tick.peek() + 1;
                            reload_tick.set(n);
                        }
                    },
                    {crate::i18n::tr(&ui_lang, "Retry")}
                }
            }
        } else if loading() {
            crate::ui::cards::VideoSkeletonGrid { count: 8 }
        } else {
            if let Some(corr) = spelling_correction() {
                div { class: "panel-card row-gap", style: "padding: 0.625rem 0.875rem; margin-bottom: 0.875rem;",
                    span { class: "card-sub", {crate::i18n::tr(&ui_lang, "Showing results for")} }
                    button {
                        class: "rich-link",
                        r#type: "button",
                        style: "font-weight: 600;",
                        onclick: move |_| {
                            let f = *filter.peek();
                            nav.navigate(Route::Search {
                                query: corr.clone(),
                                filter: f,
                            });
                        },
                        "{corr}"
                    }
                }
            }
            if !has_visible {
                if !raw_items.is_empty() && settings.hide_shorts {
                    div { class: "status-box",
                        {crate::i18n::tr(&ui_lang, "All loaded video results are Shorts (hidden by your Hide Shorts setting).")}
                    }
                } else {
                    div { class: "status-box", {crate::i18n::tr(&ui_lang, "No matching results.")} }
                }
            } else {
                for (ridx, run) in runs.into_iter().enumerate() {
                    match run {
                        ResultRun::Channels(chans) => rsx! {
                            div { key: "run-ch-{ridx}",
                                for c in chans.into_iter() {
                                    ChannelCard {
                                        key: "ch-{c.id}",
                                        channel: c,
                                        on_open: move |cid: String| nav.navigate(Route::Channel { channel_id: cid }),
                                    }
                                }
                            }
                        },
                        ResultRun::Grid(grid_items) => rsx! {
                            div { key: "run-grid-{ridx}", class: "video-grid", style: "margin-bottom: 1rem;",
                                for item in grid_items.into_iter() {
                                    match item {
                                        Item::Video(v) => rsx! {
                                            VideoCard {
                                                key: "vid-{v.id}",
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
                                                key: "pl-{p.id}",
                                                playlist: p,
                                                on_open: move |pid: String| nav.navigate(Route::Playlist {
                                                    playlist_id: pid,
                                                }),
                                            }
                                        },
                                        _ => rsx! {},
                                    }
                                }
                            }
                        },
                        ResultRun::Shorts(shorts) => rsx! {
                            div { key: "run-sh-{ridx}", class: "shorts-grid",
                                for sv in shorts.into_iter() {
                                    ShortCard {
                                        key: "sh-{sv.id}",
                                        video: sv,
                                        on_open: move |vid: VideoItem| nav.navigate(Route::Shorts {
                                            video_id: Some(vid.id),
                                        }),
                                    }
                                }
                            }
                        },
                        ResultRun::Posts(posts) => rsx! {
                            div {
                                key: "run-post-{ridx}",
                                style: "display: flex; flex-direction: column; gap: 0.75rem; margin-bottom: 1rem; max-width: 45rem;",
                                for post in posts.into_iter() {
                                    PostCard {
                                        key: "post-{post.id}",
                                        post,
                                        on_channel: move |cid: String| nav.navigate(Route::Channel { channel_id: cid }),
                                    }
                                }
                            }
                        },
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
                    && raw_items.len() < MAX_SEARCH_ITEMS
                {
                    div { id: "yt-inf-search", class: "infinite-sentinel" }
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
