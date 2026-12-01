use crate::i18n::tr;
use crate::state::{AppContext, AuthState, NavState, PlayerState, Route};
use crate::ui::icons::{
    IconChevronDown, IconChevronUp, IconClose, IconComment, IconHeart, IconLoop, IconNext,
    IconPause, IconPlay, IconShare, IconThumbDown, IconThumbUp, IconVolumeHigh, IconVolumeMute,
};
use dioxus::html::geometry::WheelDelta;
use dioxus::prelude::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use yt_core::innertube::default_thumb;
use yt_core::json::compact_number;
use yt_core::{Item, SearchFilter, VideoItem};

fn clear_flash_msg(mut action_msg: Signal<Option<String>>, mut action_msg_seq: Signal<u64>) {
    let seq = *action_msg_seq.peek() + 1;
    action_msg_seq.set(seq);
    action_msg.set(None);
}

fn set_flash_msg(
    mut action_msg: Signal<Option<String>>,
    mut action_msg_seq: Signal<u64>,
    msg: String,
) {
    let seq = *action_msg_seq.peek() + 1;
    action_msg_seq.set(seq);
    action_msg.set(Some(msg));
    spawn(async move {
        tokio::time::sleep(Duration::from_millis(2500)).await;
        if *action_msg_seq.peek() == seq {
            action_msg.set(None);
        }
    });
}

fn step_short_by(
    list: Signal<Vec<VideoItem>>,
    mut idx: Signal<usize>,
    action_msg: Signal<Option<String>>,
    action_msg_seq: Signal<u64>,
    delta: isize,
) {
    let len = list.peek().len();
    if len == 0 {
        return;
    }
    let cur = *idx.peek() as isize;
    let next = (cur + delta).clamp(0, len.saturating_sub(1) as isize) as usize;
    if next != *idx.peek() {
        idx.set(next);
        clear_flash_msg(action_msg, action_msg_seq);
    }
}

fn handle_shorts_wheel(
    e: WheelEvent,
    mut last_wheel_at: Signal<Option<Instant>>,
    list: Signal<Vec<VideoItem>>,
    idx: Signal<usize>,
    action_msg: Signal<Option<String>>,
    action_msg_seq: Signal<u64>,
) {
    e.prevent_default();
    let dy = match e.delta() {
        WheelDelta::Pixels(v) => v.y,
        WheelDelta::Lines(v) => v.y * 32.0,
        WheelDelta::Pages(v) => v.y * 400.0,
    };
    if dy.abs() < 15.0 {
        return;
    }
    let now = Instant::now();
    if let Some(prev) = *last_wheel_at.peek()
        && now.duration_since(prev) < Duration::from_millis(350)
    {
        return;
    }
    last_wheel_at.set(Some(now));
    step_short_by(
        list,
        idx,
        action_msg,
        action_msg_seq,
        if dy > 0.0 { 1 } else { -1 },
    );
}

pub(super) fn format_optimistic_likes(
    watch_likes: Option<&str>,
    ryd_likes: Option<u64>,
    base_rating: i8,
    cur_rating: i8,
    fallback_label: &str,
) -> String {
    let delta: i64 =
        (if cur_rating == 1 { 1 } else { 0 }) - (if base_rating == 1 { 1 } else { 0 });
    if let Some(txt) = watch_likes.filter(|s| !s.trim().is_empty()) {
        let digits_only = txt.trim().replace(',', "");
        if let Ok(n) = digits_only.parse::<i64>() {
            let next = (n + delta).max(0);
            return if next == 0 && cur_rating != 1 {
                fallback_label.into()
            } else {
                compact_number(next as u64)
            };
        }
        if delta != 0
            && let Some(r) = ryd_likes
        {
            return compact_number((r as i64 + delta).max(0) as u64);
        }
        return txt.to_string();
    }
    if let Some(r) = ryd_likes {
        return compact_number((r as i64 + delta).max(0) as u64);
    }
    if delta > 0 {
        "1".into()
    } else {
        fallback_label.into()
    }
}

#[allow(clippy::too_many_arguments)]
fn trigger_short_like_only(
    vid: String,
    mut rating: Signal<i8>,
    mut like_flash: Signal<Option<u64>>,
    mut like_flash_seq: Signal<u64>,
    store: &std::sync::Arc<yt_store::Store>,
    yt: &yt_core::YtClient,
    action_msg: Signal<Option<String>>,
    action_msg_seq: Signal<u64>,
) {
    if vid.is_empty() {
        return;
    }
    let seq = *like_flash_seq.peek() + 1;
    like_flash_seq.set(seq);
    like_flash.set(Some(seq));
    spawn(async move {
        tokio::time::sleep(Duration::from_millis(650)).await;
        if *like_flash_seq.peek() == seq {
            like_flash.set(None);
        }
    });
    let prev = *rating.peek();
    if prev == 1 {
        return;
    }
    rating.set(1);
    store.set_rating(&vid, 1);
    if yt.is_signed_in() {
        let yt = yt.clone();
        let store = std::sync::Arc::clone(store);
        spawn(async move {
            if let Err(e) = yt.rate_video(&vid, 1).await {
                rating.set(prev);
                store.set_rating(&vid, prev);
                set_flash_msg(action_msg, action_msg_seq, e.to_string());
            }
        });
    }
}

fn format_short_speed(spd: f64) -> String {
    let num = format!("{spd:.2}");
    let trimmed = num.trim_end_matches('0').trim_end_matches('.');
    format!("{trimmed}x")
}

#[component]
pub fn ShortsPage(initial_id: Option<String>) -> Element {
    let ctx = use_context::<AppContext>();
    let auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();
    let mut player = use_context::<PlayerState>();

    let mut list = use_signal(Vec::<VideoItem>::new);
    let idx = use_signal(|| 0usize);
    let mut continuation = use_signal(|| None::<String>);
    let mut shorts_search_cont = use_signal(|| None::<String>);
    let mut loading_feed = use_signal(|| true);
    let mut loading_more = use_signal(|| false);
    let mut feed_error = use_signal(|| None::<String>);

    let mut show_comments = use_signal(|| false);
    let mut subscribed = use_signal(|| false);
    let mut rating = use_signal(|| 0i8);
    let mut base_rating = use_signal(|| 0i8);
    let mut synced_vid = use_signal(|| None::<String>);
    let action_msg = use_signal(|| None::<String>);
    let action_msg_seq = use_signal(|| 0u64);

    let mut last_nav_seq = use_signal(|| player.shorts_nav_req.peek().0);
    let mut last_escape_tick = use_signal(|| *nav.escape_tick.peek());
    let mut play_flash = use_signal(|| None::<(u64, bool)>);
    let mut play_flash_seq = use_signal(|| 0u64);
    let like_flash = use_signal(|| None::<u64>);
    let like_flash_seq = use_signal(|| 0u64);
    let mut shorts_click_seq = use_signal(|| 0u64);
    let mut prev_play_state = use_signal(|| None::<(String, bool)>);
    let mut started_short_id = use_signal(|| None::<String>);
    let mut watch_wait_done = use_signal(|| None::<String>);
    let last_wheel_at = use_signal(|| None::<Instant>);
    let mut touch_start_pos = use_signal(|| None::<(f64, f64)>);
    let alive = use_hook(|| Arc::new(AtomicBool::new(true)));

    use_hook(move || {
        let def_spd = nav.settings.peek().default_speed;
        if def_spd.is_finite() && def_spd > 0.0 {
            player.playback_rate.set(def_spd);
        }
    });

    {
        let alive_drop = Arc::clone(&alive);
        use_drop(move || {
            alive_drop.store(false, Ordering::SeqCst);
            player.loop_playback.set(false);
            let _ = document::eval("window.__ytShortsDblClick = null;");
        });
    }

    let ctx_dbl = ctx.clone();
    let alive_dbl = Arc::clone(&alive);
    use_hook(move || {
        spawn(async move {
            let mut eval = document::eval(
                "window.__ytShortsDblClick = () => dioxus.send(true); await new Promise(() => {});",
            );
            while let Ok(true) = eval.recv::<bool>().await {
                if !alive_dbl.load(Ordering::SeqCst) {
                    break;
                }
                let vid = list
                    .peek()
                    .get(*idx.peek())
                    .map(|v| v.id.clone())
                    .unwrap_or_default();
                trigger_short_like_only(
                    vid,
                    rating,
                    like_flash,
                    like_flash_seq,
                    &ctx_dbl.store,
                    &ctx_dbl.yt,
                    action_msg,
                    action_msg_seq,
                );
            }
        });
    });

    use_effect(move || {
        let tick = *nav.escape_tick.read();
        if tick != *last_escape_tick.peek() {
            last_escape_tick.set(tick);
            if *show_comments.peek() {
                show_comments.set(false);
            }
        }
    });

    use_effect(move || {
        let playing_now = *player.playing.read();
        let active_id = player.active.read().as_ref().map(|a| a.video.id.clone());
        let Some(vid) = active_id else {
            return;
        };
        let prev = prev_play_state.peek().clone();
        if prev.as_ref().map(|(id, _)| id.as_str()) != Some(vid.as_str()) {
            prev_play_state.set(Some((vid.clone(), playing_now)));
            if playing_now {
                started_short_id.set(Some(vid));
            } else {
                started_short_id.set(None);
            }
            play_flash.set(None);
            return;
        }
        if prev.is_some_and(|(_, was_playing)| was_playing != playing_now) {
            prev_play_state.set(Some((vid.clone(), playing_now)));
            if playing_now && started_short_id.peek().as_deref() != Some(vid.as_str()) {
                started_short_id.set(Some(vid));
                return;
            }
            started_short_id.set(Some(vid));
            let next_seq = *play_flash_seq.peek() + 1;
            play_flash_seq.set(next_seq);
            play_flash.set(Some((next_seq, playing_now)));
            spawn(async move {
                tokio::time::sleep(Duration::from_millis(550)).await;
                if *play_flash_seq.peek() == next_seq {
                    play_flash.set(None);
                }
            });
        }
    });

    // Load initial Shorts feed on mount.
    let init_lang = nav.settings.peek().ui_language.clone();
    let init_seed = initial_id.clone();
    let ctx_init = ctx.clone();
    use_hook(move || {
        let yt = ctx_init.yt.clone();
        let store = ctx_init.store.clone();
        let seed_arg = init_seed.clone();
        let err_lang = init_lang.clone();
        spawn(async move {
            let fallback_seed = if seed_arg.is_none() && !yt.has_web_auth() {
                store
                    .history_list("", 50)
                    .into_iter()
                    .find(|h| h.video.is_short)
                    .map(|h| h.video.id)
            } else {
                None
            };
            let first_seed = seed_arg.clone().or(fallback_seed);

            let mut loaded: Vec<VideoItem> = Vec::new();
            let mut next_cont: Option<String> = None;
            let mut next_search_cont: Option<String> = None;
            let mut last_err: Option<String> = None;

            match yt.shorts_feed(None, first_seed.as_deref()).await {
                Ok((items, cont)) => {
                    loaded = items;
                    next_cont = cont;
                }
                Err(e) => last_err = Some(e.to_string()),
            }

            if loaded.is_empty() && first_seed.is_some() && seed_arg.is_none() {
                match yt.shorts_feed(None, None).await {
                    Ok((items, cont)) => {
                        loaded = items;
                        next_cont = cont;
                    }
                    Err(e) => last_err = Some(e.to_string()),
                }
            }

            if loaded.is_empty() {
                let filter = SearchFilter {
                    kind: 1,
                    duration: 1,
                    ..Default::default()
                };
                if let Ok(page) = yt.search("#shorts", &filter).await {
                    let mut shorts_only = Vec::new();
                    let mut fallback_vids = Vec::new();
                    for it in page.items {
                        if let Item::Video(mut v) = it {
                            if v.is_short {
                                shorts_only.push(v);
                            } else if v.duration_secs.is_none_or(|d| d <= 90) {
                                v.is_short = true;
                                fallback_vids.push(v);
                            }
                        }
                    }
                    loaded = if !shorts_only.is_empty() {
                        shorts_only
                    } else {
                        fallback_vids
                    };
                    next_search_cont = page.continuation;
                }
            }

            if let Some(req_id) = seed_arg {
                if let Some(pos) = loaded.iter().position(|v| v.id == req_id) {
                    if pos > 0 {
                        let picked = loaded.remove(pos);
                        loaded.insert(0, picked);
                    }
                } else {
                    loaded.insert(
                        0,
                        VideoItem {
                            id: req_id.clone(),
                            thumbnail: default_thumb(&req_id),
                            is_short: true,
                            ..Default::default()
                        },
                    );
                }
            }

            if loaded.is_empty() {
                feed_error.set(last_err.or_else(|| Some(tr(&err_lang, "No Shorts available.").into())));
            } else {
                list.set(loaded);
                continuation.set(next_cont);
                shorts_search_cont.set(next_search_cont);
            }
            loading_feed.set(false);
        });
    });

    // Sync selected Short with PlayerState and prefetch next batch when near end.
    let ctx_play = ctx.clone();
    use_effect(move || {
        let cur_idx = *idx.read();
        let cur_list = list.read();
        let cur_short = cur_list.get(cur_idx).cloned();
        let list_len = cur_list.len();
        drop(cur_list);

        let auto_adv = nav.settings.read().shorts_autoadvance;
        player.loop_playback.set(!auto_adv);
        player.force_mini.set(false);

        if let Some(short_item) = cur_short {
            let active_id = player.active.peek().as_ref().map(|a| a.video.id.clone());
            if active_id.as_deref() != Some(short_item.id.as_str()) {
                subscribed.set(false);
                player.open_short(short_item);
            }

            if cur_idx + 3 >= list_len && !*loading_more.peek() {
                if let Some(tok) = continuation.peek().clone() {
                    loading_more.set(true);
                    let yt = ctx_play.yt.clone();
                    spawn(async move {
                        if let Ok((more, next_tok)) = yt.shorts_feed(Some(&tok), None).await {
                            let mut l = list.write();
                            for v in more {
                                if !l.iter().any(|x| x.id == v.id) {
                                    l.push(v);
                                }
                            }
                            continuation.set(next_tok);
                        }
                        loading_more.set(false);
                    });
                } else if let Some(stok) = shorts_search_cont.peek().clone() {
                    loading_more.set(true);
                    let yt = ctx_play.yt.clone();
                    spawn(async move {
                        if let Ok(page) = yt.search_continue(&stok).await {
                            let mut shorts_only = Vec::new();
                            let mut fallback_vids = Vec::new();
                            for it in page.items {
                                if let Item::Video(mut v) = it {
                                    if v.is_short {
                                        shorts_only.push(v);
                                    } else if v.duration_secs.is_none_or(|d| d <= 90) {
                                        v.is_short = true;
                                        fallback_vids.push(v);
                                    }
                                }
                            }
                            let picked = if !shorts_only.is_empty() {
                                shorts_only
                            } else {
                                fallback_vids
                            };
                            let mut l = list.write();
                            for v in picked {
                                if !l.iter().any(|x| x.id == v.id) {
                                    l.push(v);
                                }
                            }
                            shorts_search_cont.set(page.continuation);
                        }
                        loading_more.set(false);
                    });
                }
            }
        }
    });

    // React to keyboard ArrowUp/ArrowDown and auto-advance signals from PersistentPlayer.
    use_effect(move || {
        let (seq, delta) = *player.shorts_nav_req.read();
        if seq != *last_nav_seq.peek() && delta != 0 {
            last_nav_seq.set(seq);
            step_short_by(list, idx, action_msg, action_msg_seq, delta as isize);
        }
    });

    // Sync subscribed/rating states when watch info arrives for the active Short.
    let ctx_meta = ctx.clone();
    use_effect(move || {
        let cur_short_id = list.read().get(*idx.read()).map(|v| v.id.clone());
        let Some(short_id) = cur_short_id else {
            return;
        };
        let active_snap = player
            .active
            .read()
            .as_ref()
            .filter(|a| a.video.id == short_id)
            .cloned();
        let Some(active) = active_snap else {
            return;
        };
        if let Some(w) = &active.watch
            && synced_vid.peek().as_deref() != Some(short_id.as_str())
        {
            synced_vid.set(Some(short_id.clone()));
            let is_signed = *auth.signed_in.peek();
            let is_sub = if !w.channel.id.is_empty() {
                if is_signed {
                    if w.is_subscribed && !ctx_meta.store.is_subscribed(&w.channel.id) {
                        ctx_meta.store.subscribe(
                            &w.channel.id,
                            &w.channel.name,
                            w.channel.avatar.as_deref(),
                        );
                    } else if !w.is_subscribed && ctx_meta.store.is_subscribed(&w.channel.id) {
                        ctx_meta.store.unsubscribe(&w.channel.id);
                    }
                    w.is_subscribed
                } else {
                    ctx_meta.store.is_subscribed(&w.channel.id)
                }
            } else {
                false
            };
            subscribed.set(is_sub);
            let init_rating = if is_signed {
                ctx_meta.store.set_rating(&short_id, w.like_status);
                base_rating.set(w.like_status);
                w.like_status
            } else {
                base_rating.set(0);
                ctx_meta.store.rating(&short_id)
            };
            rating.set(init_rating);
        } else if synced_vid.peek().as_deref() != Some(short_id.as_str()) {
            subscribed.set(false);
            let local_r = ctx_meta.store.rating(&short_id);
            rating.set(local_r);
            base_rating.set(local_r);
        }
        if !active.loading {
            let spd = *player.playback_rate.peek();
            if (spd - 1.0).abs() > 0.01 {
                let _ = document::eval(&format!(
                    "if (window.__ytSetSpeed) {{ window.__ytSetSpeed({spd}); }} else {{ const v = document.getElementById('yt-shorts-video') || document.getElementById('yt-video'); if (v) v.playbackRate = {spd}; }}"
                ));
            }
        }
        if !active.loading && active.watch.is_none() && watch_wait_done.peek().as_deref() != Some(short_id.as_str()) {
            let sid = short_id.clone();
            spawn(async move {
                tokio::time::sleep(Duration::from_millis(1200)).await;
                if list.peek().get(*idx.peek()).map(|v| v.id.as_str()) == Some(sid.as_str()) {
                    watch_wait_done.set(Some(sid));
                }
            });
        }
    });

    let cur_idx = idx();
    let cur_list = list.read().clone();
    let total_len = cur_list.len();
    let cur_short = cur_list.get(cur_idx).cloned();
    let cur_short_id = cur_short.as_ref().map(|v| v.id.clone()).unwrap_or_default();

    let active_media = player
        .active
        .read()
        .as_ref()
        .filter(|a| a.video.id == cur_short_id)
        .cloned();
    let watch = active_media.as_ref().and_then(|a| a.watch.clone());
    let stream = active_media.as_ref().and_then(|a| a.stream.clone());
    let ryd = active_media.as_ref().and_then(|a| a.ryd.clone());
    let active_loading = active_media.as_ref().is_some_and(|a| a.loading);
    let active_error = active_media.as_ref().and_then(|a| a.error.clone());
    let is_muted = *player.muted.read();

    let display_title = watch
        .as_ref()
        .map(|w| w.title.clone())
        .filter(|t| !t.is_empty())
        .or_else(|| stream.as_ref().map(|s| s.title.clone()).filter(|t| !t.is_empty()))
        .or_else(|| cur_short.as_ref().map(|v| v.title.clone()).filter(|t| !t.is_empty()))
        .unwrap_or_else(|| cur_short_id.clone());
    let channel_id = watch
        .as_ref()
        .map(|w| w.channel.id.clone())
        .filter(|id| !id.is_empty())
        .or_else(|| stream.as_ref().map(|s| s.channel_id.clone()).filter(|id| !id.is_empty()))
        .or_else(|| cur_short.as_ref().and_then(|v| v.channel_id.clone()))
        .unwrap_or_default();
    let channel_name = watch
        .as_ref()
        .map(|w| w.channel.name.clone())
        .filter(|n| !n.is_empty())
        .or_else(|| stream.as_ref().map(|s| s.author.clone()).filter(|n| !n.is_empty()))
        .or_else(|| cur_short.as_ref().map(|v| v.channel_name.clone()).filter(|n| !n.is_empty()))
        .unwrap_or_default();
    let channel_avatar = watch
        .as_ref()
        .and_then(|w| w.channel.avatar.clone())
        .or_else(|| cur_short.as_ref().and_then(|v| v.channel_avatar.clone()));
    let thumb_url = cur_short
        .as_ref()
        .map(|v| v.thumbnail.clone())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| {
            if cur_short_id.is_empty() {
                String::new()
            } else {
                default_thumb(&cur_short_id)
            }
        });

    let settings_snap = nav.settings.read().clone();
    let ui_lang = settings_snap.ui_language.clone();
    let likes_str = format_optimistic_likes(
        watch.as_ref().and_then(|w| w.likes_text.as_deref()),
        ryd.as_ref().map(|r| r.likes),
        base_rating(),
        rating(),
        tr(&ui_lang, "Like"),
    );
    let dislikes_str = if settings_snap.ryd {
        ryd.as_ref()
            .map(|r| compact_number(r.dislikes))
            .unwrap_or_else(|| tr(&ui_lang, "Dislike").into())
    } else {
        tr(&ui_lang, "Dislike").into()
    };
    let comment_cnt_str = watch
        .as_ref()
        .and_then(|w| w.comment_count_text.clone())
        .unwrap_or_else(|| tr(&ui_lang, "Comments").into());
    let auto_adv = settings_snap.shorts_autoadvance;
    let flash_state = play_flash();
    let show_like_flash = like_flash().is_some();
    let cur_speed = *player.playback_rate.read();
    let cur_vol_pct = (*player.volume.read() * 100.0).clamp(0.0, 100.0);
    let shorts_vol_display = if is_muted {
        0
    } else {
        cur_vol_pct.round() as i64
    };
    let wait_done = watch_wait_done().as_deref() == Some(cur_short_id.as_str());

    if loading_feed() && cur_short.is_none() {
        return rsx! { div { class: "status-box", {tr(&ui_lang, "Loading...")} } };
    }
    if let Some(err) = feed_error() && cur_short.is_none() {
        return rsx! { div { class: "status-box status-err", "{err}" } };
    }

    rsx! {
        div { class: "shorts-stage",
            div {
                class: "shorts-frame",
                onwheel: move |e| handle_shorts_wheel(e, last_wheel_at, list, idx, action_msg, action_msg_seq),
                ontouchstart: move |e: TouchEvent| {
                    if let Some(t) = e.touches().first() {
                        let c = t.client_coordinates();
                        touch_start_pos.set(Some((c.x, c.y)));
                    }
                },
                ontouchend: move |e: TouchEvent| {
                    let Some((start_x, start_y)) = touch_start_pos.take() else {
                        return;
                    };
                    if let Some(t) = e.touches_changed().first() {
                        let c = t.client_coordinates();
                        let dx = c.x - start_x;
                        let dy = start_y - c.y;
                        if dy.abs() >= 45.0 && dy.abs() > dx.abs() * 1.25 {
                            step_short_by(
                                list,
                                idx,
                                action_msg,
                                action_msg_seq,
                                if dy > 0.0 { 1 } else { -1 },
                            );
                        }
                    }
                },
                div {
                    id: "yt-shorts-player-slot",
                    class: "shorts-slot",
                    style: "position: relative; overflow: hidden; cursor: pointer;",
                    onclick: move |_| {
                        let seq = *shorts_click_seq.peek() + 1;
                        shorts_click_seq.set(seq);
                        spawn(async move {
                            tokio::time::sleep(Duration::from_millis(220)).await;
                            if *shorts_click_seq.peek() == seq {
                                let _ = document::eval(
                                    "if (window.__ytPlayPause) { window.__ytPlayPause(); } else { const v = document.getElementById('yt-shorts-video') || document.getElementById('yt-video'); if (v) { if (v.paused || v.ended) v.play().catch(() => {}); else v.pause(); } }",
                                );
                            }
                        });
                    },
                    ondoubleclick: {
                        let store = ctx.store.clone();
                        let yt = ctx.yt.clone();
                        let vid = cur_short_id.clone();
                        move |_| {
                            let next = *shorts_click_seq.peek() + 1;
                            shorts_click_seq.set(next);
                            trigger_short_like_only(
                                vid.clone(),
                                rating,
                                like_flash,
                                like_flash_seq,
                                &store,
                                &yt,
                                action_msg,
                                action_msg_seq,
                            );
                        }
                    },
                    if !thumb_url.is_empty() {
                        img {
                            src: "{thumb_url}",
                            alt: "{display_title}",
                            style: "position: absolute; inset: 0; width: 100%; height: 100%; object-fit: cover; pointer-events: none; z-index: 0;",
                        }
                    }
                }
                if show_like_flash {
                    div { class: "shorts-like-flash",
                        IconHeart { size: 34 }
                    }
                } else if let Some((_, is_playing_now)) = flash_state {
                    div { class: "shorts-play-flash",
                        if is_playing_now {
                            IconPlay { size: 28 }
                        } else {
                            IconPause { size: 28 }
                        }
                    }
                }
                if !cur_short_id.is_empty() {
                    div {
                        class: "shorts-overlay-meta",
                        onclick: move |e| e.stop_propagation(),
                        ondoubleclick: move |e| e.stop_propagation(),
                        ontouchstart: move |e| e.stop_propagation(),
                        ontouchend: move |e| e.stop_propagation(),
                        div { class: "row-gap", style: "margin-bottom: 6px; flex-wrap: nowrap;",
                            if let Some(av) = &channel_avatar {
                                img {
                                    class: "avatar-xs",
                                    src: "{av}",
                                    style: "cursor: pointer;",
                                    onclick: {
                                        let cid = channel_id.clone();
                                        move |_| {
                                            if !cid.is_empty() {
                                                nav.navigate(Route::Channel { channel_id: cid.clone() });
                                            }
                                        }
                                    }
                                }
                            }
                            if !channel_name.is_empty() {
                                span {
                                    style: "font-weight: 700; cursor: pointer; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;",
                                    onclick: {
                                        let cid = channel_id.clone();
                                        move |_| {
                                            if !cid.is_empty() {
                                                nav.navigate(Route::Channel { channel_id: cid.clone() });
                                            }
                                        }
                                    },
                                    "{channel_name}"
                                }
                            }
                            if !channel_id.is_empty() {
                                button {
                                    class: if subscribed() { "btn" } else { "btn btn-primary" },
                                    style: "padding: 3px 10px; font-size: 12px; flex-shrink: 0;",
                                    onclick: {
                                        let store = ctx.store.clone();
                                        let yt = ctx.yt.clone();
                                        let cid = channel_id.clone();
                                        let cname = channel_name.clone();
                                        let cav = channel_avatar.clone();
                                        move |_| {
                                            let prev = *subscribed.peek();
                                            let next = !prev;
                                            subscribed.set(next);
                                            if next {
                                                store.subscribe(&cid, &cname, cav.as_deref());
                                            } else {
                                                store.unsubscribe(&cid);
                                            }
                                            nav.bump_subs();
                                            if yt.is_signed_in() {
                                                let yt = yt.clone();
                                                let store = store.clone();
                                                let cid = cid.clone();
                                                let cname = cname.clone();
                                                let cav = cav.clone();
                                                spawn(async move {
                                                    if let Err(e) = yt.set_subscribed(&cid, next).await {
                                                        subscribed.set(prev);
                                                        if prev {
                                                            store.subscribe(&cid, &cname, cav.as_deref());
                                                        } else {
                                                            store.unsubscribe(&cid);
                                                        }
                                                        nav.bump_subs();
                                                        set_flash_msg(action_msg, action_msg_seq, e.to_string());
                                                    }
                                                });
                                            }
                                        }
                                    },
                                    {if subscribed() { tr(&ui_lang, "Subscribed") } else { tr(&ui_lang, "Subscribe") }}
                                }
                            }
                        }
                        div { style: "font-weight: 600; font-size: 14px;", "{display_title}" }
                    }
                }

                div {
                    class: "shorts-rail",
                    onclick: move |e| e.stop_propagation(),
                    ondoubleclick: move |e| e.stop_propagation(),
                    ontouchstart: move |e| e.stop_propagation(),
                    ontouchend: move |e| e.stop_propagation(),
                button {
                    class: "shorts-rail-btn",
                    r#type: "button",
                    disabled: cur_idx == 0,
                    onclick: move |_| step_short_by(list, idx, action_msg, action_msg_seq, -1),
                    div { class: "shorts-rail-circle", IconChevronUp { size: 22 } }
                    span { {tr(&ui_lang, "Previous")} }
                }
                button {
                    class: "shorts-rail-btn",
                    r#type: "button",
                    disabled: cur_idx + 1 >= total_len,
                    onclick: move |_| step_short_by(list, idx, action_msg, action_msg_seq, 1),
                    div { class: "shorts-rail-circle", IconChevronDown { size: 22 } }
                    span { {tr(&ui_lang, "Next")} }
                }
                button {
                    class: "shorts-rail-btn",
                    r#type: "button",
                    onclick: {
                        let store = ctx.store.clone();
                        let yt = ctx.yt.clone();
                        let vid = cur_short_id.clone();
                        move |_| {
                            if vid.is_empty() {
                                return;
                            }
                            let prev = *rating.peek();
                            let next = if prev == 1 { 0 } else { 1 };
                            rating.set(next);
                            store.set_rating(&vid, next);
                            if yt.is_signed_in() {
                                let yt = yt.clone();
                                let store = store.clone();
                                let vid = vid.clone();
                                spawn(async move {
                                    if let Err(e) = yt.rate_video(&vid, next).await {
                                        rating.set(prev);
                                        store.set_rating(&vid, prev);
                                        set_flash_msg(action_msg, action_msg_seq, e.to_string());
                                    }
                                });
                            }
                        }
                    },
                    div {
                        class: if rating() == 1 { "shorts-rail-circle active" } else { "shorts-rail-circle" },
                        IconThumbUp { size: 20 }
                    }
                    span { "{likes_str}" }
                }
                button {
                    class: "shorts-rail-btn",
                    r#type: "button",
                    onclick: {
                        let store = ctx.store.clone();
                        let yt = ctx.yt.clone();
                        let vid = cur_short_id.clone();
                        move |_| {
                            if vid.is_empty() {
                                return;
                            }
                            let prev = *rating.peek();
                            let next = if prev == -1 { 0 } else { -1 };
                            rating.set(next);
                            store.set_rating(&vid, next);
                            if yt.is_signed_in() {
                                let yt = yt.clone();
                                let store = store.clone();
                                let vid = vid.clone();
                                spawn(async move {
                                    if let Err(e) = yt.rate_video(&vid, next).await {
                                        rating.set(prev);
                                        store.set_rating(&vid, prev);
                                        set_flash_msg(action_msg, action_msg_seq, e.to_string());
                                    }
                                });
                            }
                        }
                    },
                    div {
                        class: if rating() == -1 { "shorts-rail-circle active" } else { "shorts-rail-circle" },
                        IconThumbDown { size: 20 }
                    }
                    span { "{dislikes_str}" }
                }
                button {
                    class: "shorts-rail-btn",
                    r#type: "button",
                    onclick: move |_| {
                        let next = !*show_comments.peek();
                        show_comments.set(next);
                    },
                    div {
                        class: if show_comments() { "shorts-rail-circle active" } else { "shorts-rail-circle" },
                        IconComment { size: 20 }
                    }
                    span { "{comment_cnt_str}" }
                }
                button {
                    class: "shorts-rail-btn",
                    r#type: "button",
                    onclick: move |_| {
                        let next = !*player.muted.peek();
                        player.muted.set(next);
                    },
                    div {
                        class: if is_muted { "shorts-rail-circle active" } else { "shorts-rail-circle" },
                        if is_muted {
                            IconVolumeMute { size: 20 }
                        } else {
                            IconVolumeHigh { size: 20 }
                        }
                    }
                    span { {if is_muted { tr(&ui_lang, "Unmute") } else { tr(&ui_lang, "Mute") }} }
                }
                div { class: "shorts-vol-wrap",
                    input {
                        r#type: "range",
                        class: "shorts-vol-slider",
                        min: "0",
                        max: "100",
                        value: "{shorts_vol_display}",
                        title: tr(&ui_lang, "Volume"),
                        oninput: move |e| {
                            if let Ok(v) = e.value().parse::<f64>() {
                                let clamped = v.clamp(0.0, 100.0);
                                let vol_f = (clamped / 100.0).clamp(0.0, 1.0);
                                player.volume.set(vol_f);
                                let muted_js = clamped <= 0.0;
                                if *player.muted.peek() != muted_js {
                                    player.muted.set(muted_js);
                                }
                                let _ = document::eval(&format!(
                                    "if (window.__ytSetVol) {{ window.__ytSetVol({vol_f}, {muted_js}); }} else {{ const v = document.getElementById('yt-shorts-video') || document.getElementById('yt-video'); if (v) {{ v.volume = {vol_f}; v.muted = {muted_js}; }} }}"
                                ));
                            }
                        },
                        onchange: {
                            let store = ctx.store.clone();
                            move |e| {
                                if let Ok(v) = e.value().parse::<f64>() {
                                    let clamped = v.clamp(0.0, 100.0);
                                    player.volume.set((clamped / 100.0).clamp(0.0, 1.0));
                                    if let Ok(s) = store.update_settings(|s| s.volume = clamped) {
                                        nav.settings.set((*s).clone());
                                    }
                                }
                            }
                        },
                    }
                }
                button {
                    class: "shorts-rail-btn",
                    r#type: "button",
                    title: tr(&ui_lang, "Speed"),
                    onclick: move |_| {
                        let cur = *player.playback_rate.peek();
                        let next = if (cur - 1.0).abs() < 0.05 {
                            1.25
                        } else if (cur - 1.25).abs() < 0.05 {
                            1.5
                        } else if (cur - 1.5).abs() < 0.05 {
                            2.0
                        } else {
                            1.0
                        };
                        player.playback_rate.set(next);
                        let _ = document::eval(&format!(
                            "if (window.__ytSetSpeed) {{ window.__ytSetSpeed({next}); }} else {{ const v = document.getElementById('yt-shorts-video') || document.getElementById('yt-video'); if (v) v.playbackRate = {next}; }}"
                        ));
                    },
                    div {
                        class: if (cur_speed - 1.0).abs() > 0.01 {
                            "shorts-rail-circle shorts-speed-btn active"
                        } else {
                            "shorts-rail-circle shorts-speed-btn"
                        },
                        {format_short_speed(cur_speed)}
                    }
                    span { {tr(&ui_lang, "Speed")} }
                }
                button {
                    class: "shorts-rail-btn",
                    r#type: "button",
                    onclick: {
                        let ctx = ctx.clone();
                        move |_| {
                            let next_val = !nav.settings.peek().shorts_autoadvance;
                            let updated = ctx.apply_settings(|st| st.shorts_autoadvance = next_val);
                            nav.settings.set(updated);
                            player.loop_playback.set(!next_val);
                        }
                    },
                    div {
                        class: if auto_adv { "shorts-rail-circle active" } else { "shorts-rail-circle" },
                        if auto_adv {
                            IconNext { size: 20 }
                        } else {
                            IconLoop { size: 20 }
                        }
                    }
                    span {
                        {if auto_adv {
                            format!("{}: {}", tr(&ui_lang, "Auto"), tr(&ui_lang, "On"))
                        } else {
                            tr(&ui_lang, "Repeat").to_string()
                        }}
                    }
                }
                button {
                    class: "shorts-rail-btn",
                    r#type: "button",
                    onclick: {
                        let vid = cur_short_id.clone();
                        let lang = ui_lang.clone();
                        move |_| {
                            if !vid.is_empty() {
                                super::copy_to_clipboard(&format!("https://youtube.com/shorts/{vid}"));
                                set_flash_msg(
                                    action_msg,
                                    action_msg_seq,
                                    tr(&lang, "Link copied").into(),
                                );
                            }
                        }
                    },
                    div { class: "shorts-rail-circle", IconShare { size: 20 } }
                    span { {tr(&ui_lang, "Share")} }
                }
                button {
                    class: "shorts-rail-btn",
                    r#type: "button",
                    onclick: {
                        let vid = cur_short_id.clone();
                        move |_| {
                            if !vid.is_empty() {
                                nav.navigate(Route::watch(vid.clone(), None));
                            }
                        }
                    },
                    div { class: "shorts-rail-circle", IconPlay { size: 20 } }
                    span { {tr(&ui_lang, "Watch")} }
                }
                }
                if let Some(msg) = action_msg() {
                    div { class: "shorts-action-toast", "{msg}" }
                }
            }

            if show_comments() && !cur_short_id.is_empty() {
                div { class: "shorts-comments-drawer",
                    div { class: "chat-header",
                        span { style: "font-weight: 700;", {tr(&ui_lang, "Comments")} }
                        button {
                            class: "icon-btn",
                            r#type: "button",
                            title: tr(&ui_lang, "Close"),
                            onclick: move |_| show_comments.set(false),
                            IconClose { size: 18 }
                        }
                    }
                    div { style: "flex: 1; overflow-y: auto; padding: 12px;",
                        if let Some(w) = &watch {
                            super::CommentsSection {
                                key: "shorts-cmts-{cur_short_id}",
                                video_id: cur_short_id.clone(),
                                comments_token: w.comments_token.clone(),
                                sort_tokens: w.comments_sort.clone(),
                                comment_count_text: w.comment_count_text.clone(),
                                create_comment_params: w.create_comment_params.clone(),
                            }
                        } else if let Some(err) = active_error {
                            div { class: "status-box status-err",
                                p { "{err}" }
                                button {
                                    class: "btn",
                                    style: "margin-top: 8px;",
                                    r#type: "button",
                                    onclick: move |_| player.reload_current(),
                                    {tr(&ui_lang, "Retry")}
                                }
                            }
                        } else if !active_loading && wait_done {
                            div { class: "status-box",
                                p { {tr(&ui_lang, "Comments could not be loaded.")} }
                                button {
                                    class: "btn",
                                    style: "margin-top: 8px;",
                                    r#type: "button",
                                    onclick: move |_| player.reload_current(),
                                    {tr(&ui_lang, "Retry")}
                                }
                            }
                        } else {
                            div { class: "card-sub", {tr(&ui_lang, "Loading...")} }
                        }
                    }
                }
            }
        }
    }
}
