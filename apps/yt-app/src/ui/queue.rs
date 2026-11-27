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
    if !(player.show_queue)() {
        return rsx! {};
    }
    rsx! { QueueDrawerPanel {} }
}

#[component]
fn QueueDrawerPanel() -> Element {
    let ctx = use_context::<AppContext>();
    let auth = use_context::<AuthState>();
    let mut player = use_context::<PlayerState>();
    let mut nav = use_context::<NavState>();

    let mut saving_pl = use_signal(|| false);
    let mut pl_name = use_signal(String::new);
    let mut save_to_yt = use_signal(|| false);
    let mut saved_msg = use_signal(|| None::<(u64, String)>);
    let mut msg_seq = use_signal(|| 0u64);
    let mut drag_src = use_signal(|| None::<usize>);
    let mut drag_over = use_signal(|| None::<usize>);

    let ui_lang = nav.settings.read().ui_language.clone();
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
            class: "queue-backdrop",
            onclick: move |_| player.show_queue.set(false),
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
                    if saving_pl() {
                        form {
                            style: "display: flex; flex-direction: column; gap: 6px;",
                            onsubmit: {
                                let store = ctx.store.clone();
                                let yt = ctx.yt.clone();
                                let lang_submit = ui_lang.clone();
                                move |e: FormEvent| {
                                    e.prevent_default();
                                    let trimmed = pl_name.peek().trim().to_string();
                                    let name = if trimmed.is_empty() {
                                        tr(&lang_submit, "Saved Queue").to_string()
                                    } else {
                                        trimmed
                                    };
                                    let also_yt = *save_to_yt.peek() && *auth.has_web.peek();
                                    let q_items = player.queue.peek().clone();
                                    if !q_items.is_empty() {
                                        let pid = store.playlist_create(&name);
                                        if pid > 0 {
                                            for v in &q_items {
                                                store.playlist_add(pid, v);
                                            }
                                        }
                                        if also_yt {
                                            let yt = yt.clone();
                                            let store = store.clone();
                                            let title = name.clone();
                                            let vids: Vec<String> =
                                                q_items.iter().map(|v| v.id.clone()).collect();
                                            let local_ok = pid > 0;
                                            let lang_yt = lang_submit.clone();
                                            spawn(async move {
                                                let text = match yt
                                                    .playlist_create(&title, PlaylistPrivacy::Private, &[])
                                                    .await
                                                {
                                                    Ok(yt_pid) => {
                                                        if pid > 0 {
                                                            store.playlist_set_yt_id(pid, Some(&yt_pid));
                                                        }
                                                        let vid_refs: Vec<&str> =
                                                            vids.iter().map(String::as_str).collect();
                                                        match yt.playlist_add_videos(&yt_pid, &vid_refs).await {
                                                            Ok(()) => {
                                                                if local_ok {
                                                                    format!(
                                                                        "{} & {} ({}) — \"{title}\"",
                                                                        tr(&lang_yt, "Saved locally"),
                                                                        tr(&lang_yt, "Saved to YouTube"),
                                                                        vids.len()
                                                                    )
                                                                } else {
                                                                    format!(
                                                                        "{} ({}) — \"{title}\"",
                                                                        tr(&lang_yt, "Saved to YouTube"),
                                                                        vids.len()
                                                                    )
                                                                }
                                                            }
                                                            Err(err) => format!(
                                                                "{}: {err}",
                                                                tr(&lang_yt, "Saved locally")
                                                            ),
                                                        }
                                                    }
                                                    Err(err) => format!(
                                                        "{}: {err}",
                                                        tr(&lang_yt, "Saved locally")
                                                    ),
                                                };
                                                let seq = *msg_seq.peek() + 1;
                                                msg_seq.set(seq);
                                                saved_msg.set(Some((seq, text)));
                                                tokio::time::sleep(Duration::from_secs(4)).await;
                                                if saved_msg.peek().as_ref().is_some_and(|(s, _)| *s == seq) {
                                                    saved_msg.set(None);
                                                }
                                            });
                                        } else {
                                            let text = if pid > 0 {
                                                format!("{} ({}) — \"{name}\"", tr(&lang_submit, "Saved"), q_items.len())
                                            } else {
                                                tr(&lang_submit, "Failed to save playlist").to_string()
                                            };
                                            let seq = *msg_seq.peek() + 1;
                                            msg_seq.set(seq);
                                            saved_msg.set(Some((seq, text)));
                                            spawn(async move {
                                                tokio::time::sleep(Duration::from_secs(4)).await;
                                                if saved_msg.peek().as_ref().is_some_and(|(s, _)| *s == seq) {
                                                    saved_msg.set(None);
                                                }
                                            });
                                        }
                                    }
                                    pl_name.set(String::new());
                                    save_to_yt.set(false);
                                    saving_pl.set(false);
                                }
                            },
                            div { class: "row-gap", style: "gap: 6px; flex-wrap: nowrap;",
                                input {
                                    class: "text-input",
                                    style: "min-width: 0; flex: 1; padding: 5px 8px; font-size: 12.5px;",
                                    placeholder: tr(&ui_lang, "New playlist name"),
                                    value: "{pl_name()}",
                                    oninput: move |e| pl_name.set(e.value()),
                                }
                                button {
                                    class: "btn btn-primary",
                                    r#type: "submit",
                                    style: "padding: 5px 10px; font-size: 12px;",
                                    {tr(&ui_lang, "Save")}
                                }
                                button {
                                    class: "btn",
                                    r#type: "button",
                                    style: "padding: 5px 9px; font-size: 12px;",
                                    onclick: move |_| {
                                        saving_pl.set(false);
                                        pl_name.set(String::new());
                                        save_to_yt.set(false);
                                    },
                                    {tr(&ui_lang, "Cancel")}
                                }
                            }
                            if *auth.has_web.read() {
                                label {
                                    class: "card-sub",
                                    style: "display: inline-flex; align-items: center; gap: 6px; font-size: 12px; cursor: pointer;",
                                    input {
                                        r#type: "checkbox",
                                        checked: save_to_yt(),
                                        onchange: move |e| save_to_yt.set(e.checked()),
                                    }
                                    {tr(&ui_lang, "Save to YouTube")}
                                }
                            }
                        }
                    } else {
                        div { class: "row-gap", style: "justify-content: space-between; gap: 8px;",
                            button {
                                class: "btn",
                                r#type: "button",
                                style: "padding: 5px 10px; font-size: 12px;",
                                disabled: q_len == 0,
                                onclick: move |_| {
                                    saved_msg.set(None);
                                    saving_pl.set(true);
                                },
                                {tr(&ui_lang, "Save as Playlist")}
                            }
                            if let Some((_, ref msg)) = saved_msg() {
                                span {
                                    style: "font-size: 12px; color: var(--text-muted); overflow: hidden; text-overflow: ellipsis; white-space: nowrap;",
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
