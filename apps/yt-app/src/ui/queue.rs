use crate::i18n::tr;
use crate::state::{AppContext, AuthState, NavState, PlayerState, Route};
use crate::ui::icons::{
    IconChevronDown, IconChevronUp, IconClose, IconPlay, IconPlayNext, IconRepeat, IconRepeatOne,
    IconShuffle, IconTrash,
};
use dioxus::prelude::*;
use std::time::Duration;
use yt_core::PlaylistPrivacy;

#[component]
pub fn QueueDrawer() -> Element {
    let player = use_context::<PlayerState>();
    let mut mounted = use_signal(|| *(player.show_queue.peek()));
    let mut close_seq = use_signal(|| 0u64);

    use_effect(move || {
        let open = (player.show_queue)();
        let next_seq = *close_seq.peek() + 1;
        close_seq.set(next_seq);
        if open {
            mounted.set(true);
        } else if *mounted.peek() {
            spawn(async move {
                tokio::time::sleep(Duration::from_millis(165)).await;
                if *close_seq.peek() == next_seq && !*player.show_queue.peek() {
                    mounted.set(false);
                }
            });
        }
    });

    let open = (player.show_queue)();
    if !mounted() && !open {
        return rsx! {};
    }
    rsx! { QueueDrawerPanel { closing: !open } }
}

#[component]
fn QueueDrawerPanel(closing: bool) -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let mut player = use_context::<PlayerState>();
    let mut nav = use_context::<NavState>();

    let mut saving_pl = use_signal(|| false);
    let mut creating = use_signal(|| false);
    let mut pl_name = use_signal(String::new);
    let mut pl_privacy = use_signal(|| PlaylistPrivacy::Private);
    let mut saved_msg = use_signal(|| None::<(u64, String)>);
    let mut msg_seq = use_signal(|| 0u64);
    let mut drag_src = use_signal(|| None::<usize>);
    let mut drag_over = use_signal(|| None::<usize>);

    let ui_lang = nav.settings.read().ui_language.clone();
    let has_web = *auth.has_web.read();
    let items = player.queue.read().clone();
    let q_len = items.len();
    let active_vid = player.active_video_id();
    let shuffle = (player.shuffle)();
    let repeat_mode = (player.repeat_mode)();

    let repeat_label = match repeat_mode {
        1 => tr(&ui_lang, "Repeat All"),
        2 => tr(&ui_lang, "Repeat One"),
        _ => tr(&ui_lang, "Off"),
    };

    rsx! {
        div {
            class: if closing { "queue-backdrop is-closing" } else { "queue-backdrop" },
            onclick: move |_| {
                if !closing {
                    player.show_queue.set(false);
                }
            },
            aside {
                class: "queue-drawer",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                div { class: "queue-header",
                    span { style: "font-weight: 700;", {format!("{} ({q_len})", tr(&ui_lang, "Playback queue"))} }
                    div { class: "row-gap", style: "gap: 6px;",
                        button {
                            class: if shuffle { "btn btn-active" } else { "btn" },
                            r#type: "button",
                            style: "padding: 4px 9px; font-size: 12px;",
                            title: tr(&ui_lang, "Shuffle"),
                            onclick: move |_| player.toggle_shuffle(),
                            IconShuffle { size: 14 }
                            {tr(&ui_lang, "Shuffle")}
                        }
                        button {
                            class: if repeat_mode != 0 { "btn btn-active" } else { "btn" },
                            r#type: "button",
                            style: "padding: 4px 9px; font-size: 12px;",
                            title: match repeat_mode {
                                1 => tr(&ui_lang, "Repeat All"),
                                2 => tr(&ui_lang, "Repeat One"),
                                _ => tr(&ui_lang, "Repeat"),
                            },
                            onclick: move |_| {
                                let next = (*player.repeat_mode.peek() + 1) % 3;
                                player.repeat_mode.set(next);
                            },
                            if repeat_mode == 2 {
                                IconRepeatOne { size: 14 }
                            } else {
                                IconRepeat { size: 14 }
                            }
                            "{repeat_label}"
                        }
                        button {
                            class: "btn",
                            r#type: "button",
                            style: "padding: 4px 9px; font-size: 12px;",
                            title: tr(&ui_lang, "Clear Queue"),
                            disabled: q_len == 0,
                            onclick: move |_| player.clear_queue(),
                            IconTrash { size: 13 }
                            {tr(&ui_lang, "Clear Queue")}
                        }
                        button {
                            class: "icon-btn",
                            r#type: "button",
                            style: "width: 28px; height: 28px;",
                            title: tr(&ui_lang, "Close"),
                            onclick: move |_| player.show_queue.set(false),
                            IconClose { size: 16 }
                        }
                    }
                }

                div { class: "queue-list",
                    if items.is_empty() {
                        div { class: "status-box", {tr(&ui_lang, "Empty queue")} }
                    } else {
                        for (i, item) in items.into_iter().enumerate() {
                            {
                                let is_current = active_vid.as_deref() == Some(item.id.as_str());
                                let is_dragging = drag_src() == Some(i);
                                let is_drag_over = drag_over() == Some(i) && !is_dragging;
                                let mut item_class = String::from("queue-item");
                                if is_current {
                                    item_class.push_str(" active");
                                }
                                if is_dragging {
                                    item_class.push_str(" dragging");
                                }
                                if is_drag_over {
                                    item_class.push_str(" drag-over");
                                }
                                let vid_id = item.id.clone();
                                let vid_nav = vid_id.clone();
                                let item_next = item.clone();
                                rsx! {
                                    div {
                                        key: "{i}-{vid_id}",
                                        class: "{item_class}",
                                        draggable: true,
                                        ondragstart: move |_| {
                                            drag_src.set(Some(i));
                                        },
                                        ondragover: move |e: DragEvent| {
                                            e.prevent_default();
                                            if *drag_over.peek() != Some(i) {
                                                drag_over.set(Some(i));
                                            }
                                        },
                                        ondragleave: move |_| {
                                            if *drag_over.peek() == Some(i) {
                                                drag_over.set(None);
                                            }
                                        },
                                        ondrop: move |e: DragEvent| {
                                            e.prevent_default();
                                            if let Some(src) = drag_src.take()
                                                && src != i
                                            {
                                                player.move_queue(src, i as i64 - src as i64);
                                            }
                                            drag_over.set(None);
                                        },
                                        ondragend: move |_| {
                                            drag_src.set(None);
                                            drag_over.set(None);
                                        },
                                        onclick: move |_| {
                                            let cur_route = nav.current();
                                            let on_watch = matches!(cur_route, Route::Watch { .. });
                                            let on_shorts = matches!(cur_route, Route::Shorts { .. });
                                            player.play_queue_index(i);
                                            if on_shorts {
                                                player.loop_playback.set(false);
                                                player.force_mini.set(false);
                                            }
                                            if on_watch || on_shorts {
                                                let pl = player
                                                    .active
                                                    .peek()
                                                    .as_ref()
                                                    .and_then(|a| a.playlist_id.clone());
                                                nav.navigate(Route::Watch {
                                                    video_id: vid_nav.clone(),
                                                    playlist_id: pl,
                                                    start_secs: None,
                                                });
                                            }
                                        },
                                        span {
                                            style: "width: 20px; display: inline-flex; align-items: center; justify-content: center; font-size: 12px; color: var(--text-muted); flex-shrink: 0;",
                                            title: if is_current { tr(&ui_lang, "Playing") } else { tr(&ui_lang, "Drag to reorder") },
                                            if is_current {
                                                IconPlay { size: 13 }
                                            } else {
                                                "{i + 1}"
                                            }
                                        }
                                        img {
                                            src: "{item.thumbnail}",
                                            loading: "lazy",
                                            alt: "{item.title}",
                                            style: "width: 72px; height: 42px; object-fit: cover; border-radius: 6px; flex-shrink: 0; background: var(--bg-card);",
                                        }
                                        div { style: "flex: 1; min-width: 0;",
                                            div {
                                                class: "card-title",
                                                style: "font-size: 13px; -webkit-line-clamp: 1;",
                                                "{item.title}"
                                            }
                                            div {
                                                class: "card-sub",
                                                style: "font-size: 11.5px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis;",
                                                "{item.channel_name}"
                                            }
                                        }
                                        div { style: "display: flex; align-items: center; gap: 2px; flex-shrink: 0;",
                                            button {
                                                class: "icon-btn",
                                                r#type: "button",
                                                style: "width: 26px; height: 26px;",
                                                title: tr(&ui_lang, "Play next in queue"),
                                                disabled: is_current,
                                                onclick: move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    player.enqueue_next(item_next.clone());
                                                },
                                                IconPlayNext { size: 15 }
                                            }
                                            button {
                                                class: "icon-btn",
                                                r#type: "button",
                                                style: "width: 26px; height: 26px;",
                                                title: tr(&ui_lang, "Move up"),
                                                disabled: i == 0,
                                                onclick: move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    player.move_queue(i, -1);
                                                },
                                                IconChevronUp { size: 15 }
                                            }
                                            button {
                                                class: "icon-btn",
                                                r#type: "button",
                                                style: "width: 26px; height: 26px;",
                                                title: tr(&ui_lang, "Move down"),
                                                disabled: i + 1 >= q_len,
                                                onclick: move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    player.move_queue(i, 1);
                                                },
                                                IconChevronDown { size: 15 }
                                            }
                                            button {
                                                class: "icon-btn",
                                                r#type: "button",
                                                style: "width: 26px; height: 26px;",
                                                title: tr(&ui_lang, "Remove"),
                                                onclick: move |e: MouseEvent| {
                                                    e.stop_propagation();
                                                    player.remove_queue_at(i);
                                                },
                                                IconClose { size: 14 }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                div {
                    style: "padding: 10px 14px; border-top: 1px solid var(--border); display: flex; flex-direction: column; gap: 8px;",
                    if saving_pl() && has_web {
                        form {
                            style: "display: flex; flex-direction: column; gap: 6px;",
                            onsubmit: {
                                let yt = ctx.yt.clone();
                                let lang_submit = ui_lang.clone();
                                move |e: FormEvent| {
                                    e.prevent_default();
                                    if *creating.peek() || !*auth.has_web.peek() {
                                        return;
                                    }
                                    let trimmed = pl_name.peek().trim().to_string();
                                    let name = if trimmed.is_empty() {
                                        tr(&lang_submit, "Saved Queue").to_string()
                                    } else {
                                        trimmed
                                    };
                                    let privacy = *pl_privacy.peek();
                                    let q_items = player.queue.peek().clone();
                                    if q_items.is_empty() {
                                        return;
                                    }
                                    let vid_ids: Vec<String> = q_items
                                        .iter()
                                        .map(|v| v.id.clone())
                                        .filter(|id| yt_core::json::is_valid_video_id(id))
                                        .collect();
                                    creating.set(true);
                                    saved_msg.set(None);
                                    let yt = yt.clone();
                                    let title = name.clone();
                                    let lang_yt = lang_submit.clone();
                                    let mut nav_q = nav;
                                    spawn(async move {
                                        let count = vid_ids.len();
                                        let res = {
                                            let id_refs: Vec<&str> =
                                                vid_ids.iter().map(String::as_str).collect();
                                            yt.playlist_create(&title, privacy, &id_refs).await
                                        };
                                        let text = match res {
                                            Ok(_new_pid) => {
                                                let _ = crate::playlist_sync::refresh_cloud_playlists(
                                                    &yt,
                                                    auth,
                                                )
                                                .await;
                                                nav_q.bump_playlists();
                                                pl_name.set(String::new());
                                                pl_privacy.set(PlaylistPrivacy::Private);
                                                saving_pl.set(false);
                                                format!(
                                                    "{} ({}) — \"{}\"",
                                                    tr(&lang_yt, "Saved to YouTube"),
                                                    count,
                                                    title
                                                )
                                            }
                                            Err(e) => {
                                                saving_pl.set(false);
                                                format!(
                                                    "{}: {e}",
                                                    tr(&lang_yt, "Failed to save playlist")
                                                )
                                            }
                                        };
                                        creating.set(false);
                                        let seq = *msg_seq.peek() + 1;
                                        msg_seq.set(seq);
                                        saved_msg.set(Some((seq, text)));
                                        tokio::time::sleep(Duration::from_secs(4)).await;
                                        if saved_msg.peek().as_ref().is_some_and(|(s, _)| *s == seq) {
                                            saved_msg.set(None);
                                        }
                                    });
                                }
                            },
                            input {
                                class: "text-input",
                                style: "min-width: 0; padding: 5px 8px; font-size: 12.5px;",
                                placeholder: tr(&ui_lang, "New playlist name"),
                                disabled: creating(),
                                value: "{pl_name()}",
                                oninput: move |e| pl_name.set(e.value()),
                            }
                            div { class: "row-gap", style: "gap: 6px; justify-content: space-between;",
                                select {
                                    class: "select-ctrl",
                                    style: "padding: 5px 8px; font-size: 12px;",
                                    disabled: creating(),
                                    value: match pl_privacy() {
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
                                        pl_privacy.set(p);
                                    },
                                    option {
                                        value: "private",
                                        selected: pl_privacy() == PlaylistPrivacy::Private,
                                        {tr(&ui_lang, "Private")}
                                    }
                                    option {
                                        value: "unlisted",
                                        selected: pl_privacy() == PlaylistPrivacy::Unlisted,
                                        {tr(&ui_lang, "Unlisted")}
                                    }
                                    option {
                                        value: "public",
                                        selected: pl_privacy() == PlaylistPrivacy::Public,
                                        {tr(&ui_lang, "Public")}
                                    }
                                }
                                div { class: "row-gap", style: "gap: 6px;",
                                    button {
                                        class: "btn btn-primary",
                                        r#type: "submit",
                                        style: "padding: 5px 10px; font-size: 12px;",
                                        disabled: creating(),
                                        {if creating() { tr(&ui_lang, "Creating...") } else { tr(&ui_lang, "Save") }}
                                    }
                                    button {
                                        class: "btn",
                                        r#type: "button",
                                        style: "padding: 5px 9px; font-size: 12px;",
                                        disabled: creating(),
                                        onclick: move |_| {
                                            saving_pl.set(false);
                                            pl_name.set(String::new());
                                            pl_privacy.set(PlaylistPrivacy::Private);
                                        },
                                        {tr(&ui_lang, "Cancel")}
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "row-gap", style: "justify-content: space-between; gap: 8px;",
                            button {
                                class: "btn",
                                r#type: "button",
                                style: "padding: 5px 10px; font-size: 12px;",
                                disabled: q_len == 0 || creating(),
                                onclick: move |_| {
                                    if !*auth.has_web.peek() {
                                        if *auth.signed_in.peek() {
                                            auth.open_connect_method();
                                        } else {
                                            auth.open_add_account();
                                        }
                                        return;
                                    }
                                    saved_msg.set(None);
                                    saving_pl.set(true);
                                },
                                {tr(&ui_lang, "Save as Playlist")}
                            }
                            if let Some((_, ref msg)) = saved_msg() {
                                span {
                                    style: "font-size: 12px; color: var(--text-muted); overflow: hidden; text-overflow: ellipsis; white-space: nowrap;",
                                    title: "{msg}",
                                    "{msg}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
