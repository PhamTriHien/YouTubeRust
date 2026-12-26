use crate::state::{AppContext, AuthState, NavState, PlayerState, Route};
use crate::ui::cards::{ChannelCard, PlaylistCard, PostCard, ShortCard, VideoCard};
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::collections::HashSet;
use std::time::Duration;
use yt_core::{ChannelNotificationPref, ChannelPage as ChannelData, ChannelSortChip, Item, VideoItem};
use yt_store::is_filtered;

const MAX_CHANNEL_ITEMS: usize = 240;

fn item_dedup_key(it: &Item) -> String {
    match it {
        Item::Video(v) => format!("v:{}", v.id),
        Item::Playlist(p) => format!("p:{}", p.id),
        Item::Channel(c) => format!("c:{}", c.id),
        Item::Post(post) => format!("post:{}", post.id),
    }
}

#[component]
pub fn ChannelPage(channel_id: String) -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();
    let mut player = use_context::<PlayerState>();

    let mut active_params = use_signal(|| None::<String>);
    let mut search_draft = use_signal(String::new);
    let mut active_search = use_signal(|| None::<String>);

    let mut channel_data = use_signal(|| None::<ChannelData>);
    let mut sort_chips = use_signal(Vec::<ChannelSortChip>::new);
    let mut active_sort_title = use_signal(|| None::<String>);
    let mut active_sort_token = use_signal(|| None::<String>);
    let mut items = use_signal(Vec::<Item>::new);
    let mut continuation = use_signal(|| None::<String>);
    let mut loading = use_signal(|| true);
    let mut loading_more = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut load_more_error = use_signal(|| None::<String>);
    let mut action_err = use_signal(|| None::<String>);
    let mut subscribed = use_signal(|| *auth.signed_in.peek() && auth.is_channel_subscribed(&channel_id));
    let mut sub_busy = use_signal(|| false);
    let mut notif_pref = use_signal(|| None::<ChannelNotificationPref>);
    let mut show_notif_menu = use_signal(|| false);
    let mut notif_busy = use_signal(|| false);
    let mut desc_expanded = use_signal(|| false);
    let mut show_about = use_signal(|| false);
    let mut copied_url = use_signal(|| false);
    let mut copy_seq = use_signal(|| 0u64);
    let mut load_seq = use_signal(|| 0u64);
    let mut reload_tick = use_signal(|| 0u64);
    let mut inf_epoch = use_signal(|| 0u64);
    let mut inf_triggered = use_signal(|| None::<String>);

    use_drop(|| {
        crate::ui::shell::stop_infinite_observer("yt-inf-channel");
    });

    let mut prev_escape = use_signal(|| *nav.escape_tick.peek());
    use_effect(move || {
        let esc = *nav.escape_tick.read();
        if esc != *prev_escape.peek() {
            prev_escape.set(esc);
            show_about.set(false);
            show_notif_menu.set(false);
        }
    });

    let ch_effect = channel_id.clone();
    let ctx_effect = ctx.clone();
    use_effect(move || {
        let params = active_params();
        let search_q = active_search();
        let _tick = *reload_tick.read();
        let _auth_ver = *auth.version.read();
        let cid = ch_effect.clone();
        let seq = *load_seq.peek() + 1;
        load_seq.set(seq);
        loading.set(true);
        loading_more.set(false);
        error.set(None);
        load_more_error.set(None);
        inf_triggered.set(None);
        active_sort_title.set(None);
        active_sort_token.set(None);
        show_notif_menu.set(false);
        let yt = ctx_effect.yt.clone();
        spawn(async move {
            if let Some(q) = search_q {
                sort_chips.set(Vec::new());
                match yt.channel_search(&cid, &q).await {
                    Ok(mut page) => {
                        if *load_seq.peek() == seq {
                            if let Some(ch) = channel_data.peek().as_ref() {
                                yt_core::backfill_items_channel_meta(&mut page.items, &ch.info);
                            }
                            let hit_cap = page.items.len() >= MAX_CHANNEL_ITEMS;
                            page.items.truncate(MAX_CHANNEL_ITEMS);
                            items.set(page.items);
                            continuation.set(if hit_cap { None } else { page.continuation });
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
                match yt.channel(&cid, params.as_deref()).await {
                    Ok(ch) => {
                        if *load_seq.peek() == seq {
                            if *auth.signed_in.peek() {
                                subscribed.set(ch.is_subscribed);
                                auth.set_channel_subscribed(ch.info.clone(), ch.is_subscribed);
                            } else {
                                subscribed.set(false);
                            }
                            notif_pref.set(ch.notification_pref);
                            sort_chips.set(ch.sort_chips.clone());
                            if let Some(sel_sort) = ch.sort_chips.iter().find(|s| s.selected) {
                                active_sort_title.set(Some(sel_sort.title.clone()));
                            }
                            let mut loaded = ch.page.items.clone();
                            let hit_cap = loaded.len() >= MAX_CHANNEL_ITEMS;
                            loaded.truncate(MAX_CHANNEL_ITEMS);
                            items.set(loaded);
                            continuation.set(if hit_cap { None } else { ch.page.continuation.clone() });
                            channel_data.set(Some(ch));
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
        let yt = ctx.yt.clone();
        move |token: String| {
            if *loading_more.peek() {
                return;
            }
            let seq = *load_seq.peek();
            loading_more.set(true);
            load_more_error.set(None);
            let yt = yt.clone();
            let info_backfill = channel_data.peek().as_ref().map(|c| c.info.clone());
            spawn(async move {
                let res = yt.browse_continue(&token).await;
                if *load_seq.peek() == seq {
                    match res {
                        Ok(mut page) => {
                            if let Some(ref info) = info_backfill {
                                yt_core::backfill_items_channel_meta(&mut page.items, info);
                            }
                            let hit_cap = {
                                let mut existing = items.write();
                                let mut seen: HashSet<String> =
                                    existing.iter().map(item_dedup_key).collect();
                                for it in page.items {
                                    if existing.len() >= MAX_CHANNEL_ITEMS {
                                        break;
                                    }
                                    if seen.insert(item_dedup_key(&it)) {
                                        existing.push(it);
                                    }
                                }
                                existing.len() >= MAX_CHANNEL_ITEMS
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

    let inf_load_more = run_load_more.clone();
    use_effect(move || {
        let enabled = nav.settings.read().infinite_scroll;
        let is_loading = loading();
        let is_loading_more = loading_more();
        let has_err = load_more_error().is_some();
        let cont = continuation();
        let item_count = items.read().len();
        let has_channel = channel_data.read().is_some();
        let next_ep = *inf_epoch.peek() + 1;
        inf_epoch.set(next_ep);

        if !enabled
            || !has_channel
            || is_loading
            || is_loading_more
            || has_err
            || item_count >= MAX_CHANNEL_ITEMS
        {
            crate::ui::shell::stop_infinite_observer("yt-inf-channel");
            return;
        }
        let Some(token) = cont else {
            crate::ui::shell::stop_infinite_observer("yt-inf-channel");
            return;
        };
        if inf_triggered.peek().as_deref() == Some(token.as_str()) {
            crate::ui::shell::stop_infinite_observer("yt-inf-channel");
            return;
        }
        let mut eval = crate::ui::shell::observe_infinite_sentinel("yt-inf-channel");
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

    let settings = nav.settings.read().clone();
    let ui_lang = settings.ui_language.clone();
    let ch_opt = channel_data.read().clone();

    if let Some(err) = error() && ch_opt.is_none() {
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
    if loading() && ch_opt.is_none() {
        return rsx! { crate::ui::cards::VideoSkeletonGrid { count: 8 } };
    }

    let Some(ch) = ch_opt else {
        return rsx! { div { class: "status-box", {crate::i18n::tr(&ui_lang, "Channel unavailable.")} } };
    };

    let cur_search = active_search();
    let cur_params = active_params();
    let raw_items = items.read().clone();
    let is_default_tab = cur_params.is_none()
        || ch
            .tabs
            .first()
            .is_some_and(|t| t.params == cur_params && t.selected);
    let is_shorts_tab = cur_search.is_none()
        && (ch.tabs.iter().any(|tab| {
            let is_active = match (&cur_params, &tab.params) {
                (Some(sel), Some(tp)) => sel == tp,
                (None, _) => tab.selected,
                _ => false,
            };
            if !is_active {
                return false;
            }
            let by_params = tab
                .params
                .as_deref()
                .is_some_and(|p| p.starts_with("EgZzaG9ydH"));
            let low = tab.title.to_ascii_lowercase();
            let by_title = low.contains("short")
                || low.contains("ngắn")
                || tab.title.contains("ショート")
                || tab.title.contains("쇼츠")
                || tab.title.contains("短视频")
                || low.contains("cortos");
            by_params || by_title
        }) || (!is_default_tab
            && !raw_items.is_empty()
            && raw_items
                .iter()
                .all(|it| matches!(it, Item::Video(v) if v.is_short))));

    let handle_opt = ch.info.handle.as_deref().filter(|s| !s.trim().is_empty());
    let subs_opt = ch
        .info
        .subscribers_text
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let vc_opt = ch
        .info
        .video_count_text
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let has_meta = handle_opt.is_some() || subs_opt.is_some() || vc_opt.is_some();

    let shorts_items: Vec<VideoItem> = if is_shorts_tab {
        raw_items
            .iter()
            .filter_map(|it| match it {
                Item::Video(v) => Some(v.clone()),
                _ => None,
            })
            .collect()
    } else {
        Vec::new()
    };
    let grid_items: Vec<Item> = if is_shorts_tab {
        raw_items
            .iter()
            .filter(|it| matches!(it, Item::Playlist(_)))
            .cloned()
            .collect()
    } else {
        raw_items
            .iter()
            .filter(|it| match it {
                Item::Video(v) => !is_filtered(v, &settings),
                Item::Playlist(_) => true,
                _ => false,
            })
            .cloned()
            .collect()
    };
    let channel_items: Vec<_> = raw_items
        .iter()
        .filter_map(|it| match it {
            Item::Channel(c) => Some(c.clone()),
            _ => None,
        })
        .collect();
    let post_items: Vec<_> = raw_items
        .iter()
        .filter_map(|it| match it {
            Item::Post(p) => Some(p.clone()),
            _ => None,
        })
        .collect();
    let show_shelves = cur_search.is_none() && is_default_tab && !ch.shelves.is_empty();
    let visible_shelves: Vec<(String, Vec<Item>)> = if show_shelves {
        ch.shelves
            .iter()
            .filter_map(|shelf| {
                let filtered: Vec<Item> = shelf
                    .items
                    .iter()
                    .filter(|it| match it {
                        Item::Video(v) => !is_filtered(v, &settings),
                        _ => true,
                    })
                    .cloned()
                    .collect();
                if filtered.is_empty() {
                    None
                } else {
                    Some((shelf.title.clone(), filtered))
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let tab_videos: Vec<VideoItem> = if !show_shelves && !is_shorts_tab {
        grid_items
            .iter()
            .filter_map(|it| match it {
                Item::Video(v) if !v.is_short => Some(v.clone()),
                _ => None,
            })
            .collect()
    } else {
        Vec::new()
    };

    let has_visible = if show_shelves {
        !visible_shelves.is_empty()
    } else {
        !shorts_items.is_empty()
            || !grid_items.is_empty()
            || !channel_items.is_empty()
            || !post_items.is_empty()
    };

    let cur_sort_chips = sort_chips.read().clone();
    let cur_sort_title = active_sort_title();
    let ch_info_for_sort = ch.info.clone();
    let channel_url = format!("https://www.youtube.com/channel/{}", ch.info.id);
    let tab_panel_key = format!("{cur_params:?}-{cur_search:?}");

    rsx! {
        if let Some(banner) = &ch.banner {
            img { class: "channel-banner", src: "{banner}", decoding: "async" }
        }
        div { class: "channel-header",
            div { class: "row-gap", style: "flex: 1; min-width: 0;",
                if let Some(av) = &ch.info.avatar {
                    img { class: "avatar-lg", src: "{av}", decoding: "async" }
                }
                div { style: "min-width: 0; flex: 1;",
                    div { class: "row-gap", style: "gap: 6px;",
                        h1 { style: "font-size: 22px; font-weight: 700;", "{ch.info.name}" }
                        if ch.info.is_verified {
                            span {
                                style: "display: inline-flex; align-items: center; color: var(--text-muted);",
                                title: crate::i18n::tr(&ui_lang, "Verified"),
                                IconVerified { size: 16 }
                            }
                        }
                    }
                    if has_meta {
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
                            if let Some(vc) = vc_opt {
                                if handle_opt.is_some() || subs_opt.is_some() {
                                    span { "· {vc}" }
                                } else {
                                    span { "{vc}" }
                                }
                            }
                        }
                    }
                    if let Some(desc) = ch.info.description.as_deref().filter(|d| !d.trim().is_empty()) {
                        {
                            let needs_toggle = desc.chars().count() > 110 || desc.contains('\n');
                            rsx! {
                                div { class: "card-sub", style: "margin-top: 4px; max-width: 680px; display: block;",
                                    div {
                                        class: if desc_expanded() { "" } else { "channel-desc-clamped" },
                                        style: "white-space: pre-wrap;",
                                        {crate::ui::pages::render_rich_text_opts(desc, player, nav, ctx.yt.clone(), false)}
                                    }
                                    if needs_toggle {
                                        button {
                                            class: "link-muted",
                                            r#type: "button",
                                            style: "margin-top: 2px; font-weight: 600; color: var(--text);",
                                            onclick: move |_| {
                                                let cur = *desc_expanded.peek();
                                                desc_expanded.set(!cur);
                                            },
                                            if desc_expanded() {
                                                {crate::i18n::tr(&ui_lang, "Less")}
                                            } else {
                                                {crate::i18n::tr(&ui_lang, "More")}
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "row-gap",
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| {
                        copied_url.set(false);
                        show_about.set(true);
                    },
                    IconInfo { size: 16 }
                    span { {crate::i18n::tr(&ui_lang, "About")} }
                }
                button {
                    class: if subscribed() { "btn" } else { "btn btn-primary" },
                    disabled: sub_busy(),
                    onclick: {
                        let ctx_sub = ctx.clone();
                        let yt = ctx.yt.clone();
                        let info = ch.info.clone();
                        move |_| {
                            if !yt.is_signed_in() {
                                auth.open_add_account();
                                return;
                            }
                            if *sub_busy.peek() {
                                return;
                            }
                            sub_busy.set(true);
                            let prev = *subscribed.peek();
                            let next = !prev;
                            subscribed.set(next);
                            if !next {
                                show_notif_menu.set(false);
                            }
                            action_err.set(None);
                            auth.set_channel_subscribed(info.clone(), next);
                            if !next {
                                ctx_sub.feed_snapshots.lock().remove("subscriptions");
                            }
                            nav.bump_subs();
                            let yt = yt.clone();
                            let info = info.clone();
                            let expected_gen = yt.auth_generation();
                            let seq = *load_seq.peek();
                            let req_params = active_params.peek().clone();
                            spawn(async move {
                                match yt.set_subscribed(&info.id, next).await {
                                    Ok(()) => {
                                        if next
                                            && yt.has_web_auth()
                                            && yt.auth_generation() == expected_gen
                                            && *load_seq.peek() == seq
                                        {
                                            yt.clear_page_cache();
                                            if let Ok(refreshed) =
                                                yt.channel(&info.id, req_params.as_deref()).await
                                                && yt.auth_generation() == expected_gen
                                                && *load_seq.peek() == seq
                                            {
                                                notif_pref.set(refreshed.notification_pref);
                                                if let Some(cur_ch) = channel_data.write().as_mut() {
                                                    cur_ch.is_subscribed = true;
                                                    cur_ch.notification_pref =
                                                        refreshed.notification_pref;
                                                    cur_ch.notification_pref_all_params =
                                                        refreshed.notification_pref_all_params;
                                                    cur_ch.notification_pref_personalized_params =
                                                        refreshed
                                                            .notification_pref_personalized_params;
                                                    cur_ch.notification_pref_none_params =
                                                        refreshed.notification_pref_none_params;
                                                }
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        if yt.auth_generation() == expected_gen {
                                            subscribed.set(prev);
                                            auth.set_channel_subscribed(info, prev);
                                            nav.bump_subs();
                                            let msg = e.to_string();
                                            action_err.set(Some(msg.clone()));
                                            nav.show_toast(msg, true);
                                        }
                                    }
                                }
                                sub_busy.set(false);
                            });
                        }
                    },
                    if subscribed() {
                        {crate::i18n::tr(&ui_lang, "Subscribed")}
                    } else {
                        {crate::i18n::tr(&ui_lang, "Subscribe")}
                    }
                }
                if subscribed()
                    && *auth.has_web.read()
                    && (ch.notification_pref_all_params.is_some()
                        || ch.notification_pref_personalized_params.is_some()
                        || ch.notification_pref_none_params.is_some())
                {
                    {
                        let pref_label = match notif_pref() {
                            Some(ChannelNotificationPref::All) => crate::i18n::tr(&ui_lang, "All"),
                            Some(ChannelNotificationPref::Personalized) => crate::i18n::tr(&ui_lang, "Personalized"),
                            Some(ChannelNotificationPref::None) => crate::i18n::tr(&ui_lang, "None"),
                            None => crate::i18n::tr(&ui_lang, "Notifications"),
                        };
                        let all_p = ch.notification_pref_all_params.clone();
                        let pers_p = ch.notification_pref_personalized_params.clone();
                        let none_p = ch.notification_pref_none_params.clone();
                        rsx! {
                            if show_notif_menu() {
                                div {
                                    style: "position: fixed; inset: 0; z-index: 44;",
                                    onclick: move |_| show_notif_menu.set(false),
                                }
                            }
                            div { class: "popover-anchor",
                                button {
                                    class: "btn",
                                    r#type: "button",
                                    disabled: notif_busy(),
                                    title: crate::i18n::tr(&ui_lang, "Notifications"),
                                    onclick: move |_| {
                                        let next = !*show_notif_menu.peek();
                                        show_notif_menu.set(next);
                                    },
                                    IconBell { size: 15 }
                                    span { "{pref_label}" }
                                    IconChevronDown { size: 14 }
                                }
                                if show_notif_menu() {
                                    div { class: "popover-menu", style: "z-index: 45; min-width: 185px;",
                                        for (kind, label_key, params_opt) in [
                                            (ChannelNotificationPref::All, "All", all_p),
                                            (ChannelNotificationPref::Personalized, "Personalized", pers_p),
                                            (ChannelNotificationPref::None, "None", none_p),
                                        ] {
                                            if let Some(params) = params_opt {
                                                {
                                                    let yt = ctx.yt.clone();
                                                    let is_cur = notif_pref() == Some(kind);
                                                    rsx! {
                                                        button {
                                                            key: "notif-{label_key}",
                                                            class: "popover-item",
                                                            r#type: "button",
                                                            disabled: notif_busy(),
                                                            onclick: move |_| {
                                                                let prev = *notif_pref.peek();
                                                                notif_pref.set(Some(kind));
                                                                notif_busy.set(true);
                                                                show_notif_menu.set(false);
                                                                action_err.set(None);
                                                                let yt = yt.clone();
                                                                let params = params.clone();
                                                                spawn(async move {
                                                                    if let Err(e) = yt.set_channel_notification_pref(&params).await {
                                                                        notif_pref.set(prev);
                                                                        action_err.set(Some(e.to_string()));
                                                                    }
                                                                    notif_busy.set(false);
                                                                });
                                                            },
                                                            span { {crate::i18n::tr(&ui_lang, label_key)} }
                                                            if is_cur {
                                                                IconCheck { size: 15 }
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

        if show_about() {
            div {
                class: "modal-backdrop",
                onclick: move |_| show_about.set(false),
                div {
                    class: "modal-dialog",
                    role: "dialog",
                    aria_modal: "true",
                    aria_label: crate::i18n::tr(&ui_lang, "About channel"),
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    div { class: "modal-header",
                        div { class: "row-gap", style: "gap: 6px; min-width: 0;",
                            h2 { style: "font-size: 18px; font-weight: 700;", "{ch.info.name}" }
                            if ch.info.is_verified {
                                IconVerified { size: 16 }
                            }
                        }
                        button {
                            class: "icon-btn",
                            r#type: "button",
                            title: crate::i18n::tr(&ui_lang, "Close"),
                            aria_label: crate::i18n::tr(&ui_lang, "Close"),
                            onclick: move |_| show_about.set(false),
                            IconClose { size: 18 }
                        }
                    }

                    if has_meta {
                        div { class: "card-sub", style: "margin-bottom: 12px;",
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
                            if let Some(vc) = vc_opt {
                                if handle_opt.is_some() || subs_opt.is_some() {
                                    span { "· {vc}" }
                                } else {
                                    span { "{vc}" }
                                }
                            }
                        }
                    }

                    div {
                        style: "max-height: 45vh; overflow-y: auto; white-space: pre-wrap; word-break: break-word; font-size: 13.5px; padding: 10px 12px; border-radius: 10px; background: var(--bg-card); border: 1px solid var(--border); margin-bottom: 14px;",
                        if let Some(desc) = ch.info.description.as_deref().filter(|d| !d.trim().is_empty()) {
                            {crate::ui::pages::render_rich_text_opts(desc, player, nav, ctx.yt.clone(), false)}
                        } else {
                            span { class: "card-sub", {crate::i18n::tr(&ui_lang, "No channel description.")} }
                        }
                    }

                    div { class: "row-gap", style: "justify-content: flex-end;",
                        button {
                            class: "btn btn-primary",
                            r#type: "button",
                            onclick: {
                                let url = channel_url.clone();
                                move |_| {
                                    super::copy_to_clipboard(&url);
                                    let next = *copy_seq.peek() + 1;
                                    copy_seq.set(next);
                                    copied_url.set(true);
                                    spawn(async move {
                                        tokio::time::sleep(Duration::from_millis(1600)).await;
                                        if *copy_seq.peek() == next {
                                            copied_url.set(false);
                                        }
                                    });
                                }
                            },
                            if copied_url() {
                                IconCheck { size: 15 }
                                span { {crate::i18n::tr(&ui_lang, "Copied")} }
                            } else {
                                IconCopy { size: 15 }
                                span { {crate::i18n::tr(&ui_lang, "Copy channel URL")} }
                            }
                        }
                    }
                }
            }
        }

        if let Some(err) = action_err() {
            div { class: "status-box status-err", style: "padding: 8px 12px;", "{err}" }
        }

        div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 14px;",
            div { class: "chips-row", style: "margin-bottom: 0;",
                for (tidx, tab) in ch.tabs.iter().enumerate() {
                    {
                        let p = tab.params.clone();
                        let active = cur_search.is_none()
                            && match (&cur_params, &p) {
                                (Some(sel), Some(tp)) => sel == tp,
                                (None, _) => tab.selected,
                                _ => false,
                            };
                        rsx! {
                            button {
                                class: if active { "chip active" } else { "chip" },
                                key: "tab-{tidx}-{tab.title}",
                                onclick: move |_| {
                                    active_search.set(None);
                                    search_draft.set(String::new());
                                    active_params.set(p.clone());
                                },
                                "{tab.title}"
                            }
                        }
                    }
                }
            }

            form {
                class: "row-gap",
                onsubmit: move |e| {
                    e.prevent_default();
                    let q = search_draft().trim().to_string();
                    if !q.is_empty() {
                        active_search.set(Some(q));
                    }
                },
                input {
                    class: "text-input",
                    placeholder: crate::i18n::tr(&ui_lang, "Search channel..."),
                    value: "{search_draft()}",
                    oninput: move |e| search_draft.set(e.value()),
                }
                button {
                    class: "btn",
                    r#type: "submit",
                    disabled: search_draft().trim().is_empty(),
                    IconSearch { size: 15 }
                    span { {crate::i18n::tr(&ui_lang, "Search")} }
                }
                if cur_search.is_some() || !search_draft().is_empty() {
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: move |_| {
                            search_draft.set(String::new());
                            active_search.set(None);
                        },
                        {crate::i18n::tr(&ui_lang, "Clear")}
                    }
                }
            }
        }

        if cur_search.is_none() && !cur_sort_chips.is_empty() {
            div { class: "chips-row", style: "margin-bottom: 14px;",
                for (sidx, chip) in cur_sort_chips.into_iter().enumerate() {
                    {
                        let chip_title = chip.title.clone();
                        let chip_token = chip.token.clone();
                        let active = match &cur_sort_title {
                            Some(sel) => sel == &chip_title,
                            None => chip.selected,
                        };
                        let yt = ctx.yt.clone();
                        let info_sort = ch_info_for_sort.clone();
                        rsx! {
                            button {
                                class: if active { "chip active" } else { "chip" },
                                key: "sort-{sidx}-{chip.title}",
                                onclick: move |_| {
                                    if chip_token.trim().is_empty() {
                                        active_search.set(None);
                                        active_sort_token.set(None);
                                        active_sort_title.set(Some(chip_title.clone()));
                                        let n = *reload_tick.peek() + 1;
                                        reload_tick.set(n);
                                        return;
                                    }
                                    let seq = *load_seq.peek() + 1;
                                    load_seq.set(seq);
                                    active_sort_title.set(Some(chip_title.clone()));
                                    active_sort_token.set(Some(chip_token.clone()));
                                    loading.set(true);
                                    loading_more.set(false);
                                    error.set(None);
                                    load_more_error.set(None);
                                    inf_triggered.set(None);
                                    let yt = yt.clone();
                                    let token = chip_token.clone();
                                    let info_backfill = info_sort.clone();
                                    spawn(async move {
                                        match yt.channel_sort(&token).await {
                                            Ok(mut page) => {
                                                if *load_seq.peek() == seq {
                                                    yt_core::backfill_items_channel_meta(&mut page.items, &info_backfill);
                                                    let hit_cap = page.items.len() >= MAX_CHANNEL_ITEMS;
                                                    page.items.truncate(MAX_CHANNEL_ITEMS);
                                                    items.set(page.items);
                                                    continuation.set(if hit_cap { None } else { page.continuation });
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
                    style: "margin-top: 10px;",
                    onclick: {
                        let yt = ctx.yt.clone();
                        let info_retry = ch_info_for_sort.clone();
                        move |_| {
                            if active_search.peek().is_none()
                                && let Some(sort_tok) = active_sort_token.peek().clone()
                            {
                                let seq = *load_seq.peek() + 1;
                                load_seq.set(seq);
                                loading.set(true);
                                loading_more.set(false);
                                error.set(None);
                                load_more_error.set(None);
                                inf_triggered.set(None);
                                let yt = yt.clone();
                                let info_backfill = info_retry.clone();
                                spawn(async move {
                                    match yt.channel_sort(&sort_tok).await {
                                        Ok(mut page) => {
                                            if *load_seq.peek() == seq {
                                                yt_core::backfill_items_channel_meta(&mut page.items, &info_backfill);
                                                let hit_cap = page.items.len() >= MAX_CHANNEL_ITEMS;
                                                page.items.truncate(MAX_CHANNEL_ITEMS);
                                                items.set(page.items);
                                                continuation.set(if hit_cap { None } else { page.continuation });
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
                            } else {
                                let n = *reload_tick.peek() + 1;
                                reload_tick.set(n);
                            }
                        }
                    },
                    {crate::i18n::tr(&ui_lang, "Retry")}
                }
            }
        } else if loading() {
            crate::ui::cards::VideoSkeletonGrid { count: 8 }
        } else {
            {
                let tab_panel_body = rsx! {
                    if !has_visible {
                if !raw_items.is_empty() && settings.hide_shorts && !is_shorts_tab {
                    div { class: "status-box",
                        {crate::i18n::tr(&ui_lang, "All loaded items are Shorts (hidden by your Hide Shorts setting).")}
                    }
                } else {
                    div { class: "status-box", {crate::i18n::tr(&ui_lang, "No items found.")} }
                }
            } else if show_shelves {
                for (sidx, (shelf_title, shelf_items)) in visible_shelves.into_iter().enumerate() {
                    {
                        let all_shorts = !shelf_items.is_empty()
                            && shelf_items
                                .iter()
                                .all(|it| matches!(it, Item::Video(v) if v.is_short));
                        let shelf_channels: Vec<_> = shelf_items
                            .iter()
                            .filter_map(|it| match it {
                                Item::Channel(c) => Some(c.clone()),
                                _ => None,
                            })
                            .collect();
                        let shelf_posts: Vec<_> = shelf_items
                            .iter()
                            .filter_map(|it| match it {
                                Item::Post(p) => Some(p.clone()),
                                _ => None,
                            })
                            .collect();
                        let shelf_grid: Vec<Item> = shelf_items
                            .iter()
                            .filter(|it| matches!(it, Item::Video(_) | Item::Playlist(_)))
                            .cloned()
                            .collect();
                        rsx! {
                            section {
                                class: "channel-shelf",
                                key: "shelf-{sidx}-{shelf_title}",
                                if !shelf_title.trim().is_empty() {
                                    h2 { class: "channel-shelf-title", "{shelf_title}" }
                                }
                                if all_shorts {
                                    div { class: "shorts-grid",
                                        for item in shelf_items.into_iter() {
                                            if let Item::Video(sv) = item {
                                                ShortCard {
                                                    key: "sh-{sidx}-{sv.id}",
                                                    video: sv,
                                                    on_open: move |vid: VideoItem| nav.navigate(Route::Shorts {
                                                        video_id: Some(vid.id),
                                                    }),
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    for c in shelf_channels.into_iter() {
                                        ChannelCard {
                                            key: "sch-{sidx}-{c.id}",
                                            channel: c,
                                            on_open: move |cid: String| nav.navigate(Route::Channel { channel_id: cid }),
                                        }
                                    }
                                    if !shelf_grid.is_empty() {
                                        div { class: "video-grid",
                                            for item in shelf_grid.into_iter() {
                                                match item {
                                                    Item::Video(v) => rsx! {
                                                        VideoCard {
                                                            key: "sv-{sidx}-{v.id}",
                                                            video: v,
                                                            on_open: move |vid: VideoItem| {
                                                                if vid.is_short {
                                                                    nav.navigate(Route::Shorts {
                                                                        video_id: Some(vid.id),
                                                                    });
                                                                } else {
                                                                    nav.navigate(Route::watch(vid.id, None));
                                                                }
                                                            },
                                                            on_channel: move |cid: String| nav.navigate(Route::Channel { channel_id: cid }),
                                                        }
                                                    },
                                                    Item::Playlist(p) => rsx! {
                                                        PlaylistCard {
                                                            key: "spl-{sidx}-{p.id}",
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
                                    }
                                    if !shelf_posts.is_empty() {
                                        div { style: "display: flex; flex-direction: column; gap: 12px; margin-top: 12px; max-width: 720px;",
                                            for post in shelf_posts.into_iter() {
                                                PostCard {
                                                    key: "spost-{sidx}-{post.id}",
                                                    post,
                                                    on_channel: move |cid: String| nav.navigate(Route::Channel { channel_id: cid }),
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
                for c in channel_items.into_iter() {
                    ChannelCard {
                        key: "ch-{c.id}",
                        channel: c,
                        on_open: move |cid: String| nav.navigate(Route::Channel { channel_id: cid }),
                    }
                }

                if !shorts_items.is_empty() {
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

                if !tab_videos.is_empty() {
                    {
                        let list_all = std::rc::Rc::new(tab_videos);
                        let first_id = list_all[0].id.clone();
                        let list_play = std::rc::Rc::clone(&list_all);
                        let list_shuf = std::rc::Rc::clone(&list_all);
                        rsx! {
                            div { class: "row-gap", style: "margin-bottom: 12px;",
                                button {
                                    class: "btn btn-primary",
                                    r#type: "button",
                                    onclick: move |_| {
                                        player.set_queue_and_play((*list_play).clone(), 0, None);
                                        nav.navigate(Route::watch(first_id.clone(), None));
                                    },
                                    IconPlay { size: 16 }
                                    span { {crate::i18n::tr(&ui_lang, "Play All")} }
                                }
                                button {
                                    class: "btn",
                                    r#type: "button",
                                    onclick: move |_| {
                                        if let Some(first_vid) =
                                            player.start_shuffled_queue((*list_shuf).clone(), None)
                                        {
                                            nav.navigate(Route::watch(first_vid.id, None));
                                        }
                                    },
                                    IconShuffle { size: 16 }
                                    span { {crate::i18n::tr(&ui_lang, "Shuffle")} }
                                }
                            }
                        }
                    }
                }

                if !grid_items.is_empty() {
                    div { class: "video-grid",
                        for item in grid_items.into_iter() {
                            match item {
                                Item::Video(v) => rsx! {
                                    VideoCard {
                                        key: "v-{v.id}",
                                        video: v,
                                        on_open: move |vid: VideoItem| {
                                            if is_shorts_tab || vid.is_short {
                                                nav.navigate(Route::Shorts {
                                                    video_id: Some(vid.id),
                                                });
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
                }

                if !post_items.is_empty() {
                    div { style: "display: flex; flex-direction: column; gap: 12px; margin-top: 12px; max-width: 720px;",
                        for post in post_items.into_iter() {
                            PostCard {
                                key: "post-{post.id}",
                                post,
                                on_channel: move |cid: String| nav.navigate(Route::Channel { channel_id: cid }),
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
                    && raw_items.len() < MAX_CHANNEL_ITEMS
                {
                    div { id: "yt-inf-channel", class: "infinite-sentinel" }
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
                };
                rsx! {
                    for (tk, body) in std::iter::once((tab_panel_key, tab_panel_body)) {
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
}
