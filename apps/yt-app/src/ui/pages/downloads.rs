use crate::state::{AppContext, NavState, OfflineEntryMeta, PlayerState, Route};
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use yt_core::VideoItem;
use yt_store::downloads::{DownloadJobSnapshot, DownloadStatus};

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn status_label(job: &DownloadJobSnapshot, ui_lang: &str) -> String {
    match &job.status {
        DownloadStatus::Queued => crate::i18n::tr(ui_lang, "Queued").into(),
        DownloadStatus::Downloading => crate::i18n::tr(ui_lang, "Downloading").into(),
        DownloadStatus::Paused => crate::i18n::tr(ui_lang, "Paused").into(),
        DownloadStatus::Finalizing => crate::i18n::tr(ui_lang, "Finalizing").into(),
        DownloadStatus::Completed => crate::i18n::tr(ui_lang, "Completed").into(),
        DownloadStatus::Cancelled => crate::i18n::tr(ui_lang, "Cancelled").into(),
        DownloadStatus::Failed => match &job.error {
            Some(err) if !err.is_empty() => {
                format!("{}: {err}", crate::i18n::tr(ui_lang, "Failed"))
            }
            _ => crate::i18n::tr(ui_lang, "Failed").into(),
        },
    }
}

#[cfg(target_os = "android")]
fn infer_media_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("m4a") => "audio/mp4",
        Some("aac") => "audio/aac",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        _ => "video/mp4",
    }
}

fn open_folder(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer").arg(dir).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(dir).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android"), not(target_os = "ios")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = dir;
    }
}

#[component]
pub fn DownloadsPage() -> Element {
    let ctx = use_context::<AppContext>();
    let mut nav = use_context::<NavState>();
    let mut player = use_context::<PlayerState>();

    let mut jobs = use_signal(|| ctx.downloads.snapshot());
    let mut offline_err = use_signal(|| None::<String>);
    let alive = use_hook(|| Arc::new(AtomicBool::new(true)));

    {
        let alive_drop = Arc::clone(&alive);
        use_drop(move || {
            alive_drop.store(false, Ordering::SeqCst);
        });
    }

    let mgr_poll = Arc::clone(&ctx.downloads);
    let alive_poll = Arc::clone(&alive);
    use_hook(move || {
        spawn(async move {
            let mut rx = mgr_poll.subscribe();
            loop {
                if !alive_poll.load(Ordering::SeqCst) {
                    break;
                }
                let next = mgr_poll.snapshot();
                if *jobs.peek() != next {
                    jobs.set(next);
                }
                if rx.changed().await.is_err() {
                    break;
                }
            }
        });
    });

    let snapshot = jobs.read().clone();
    let active_jobs: Vec<DownloadJobSnapshot> = snapshot
        .iter()
        .filter(|j| {
            matches!(
                j.status,
                DownloadStatus::Queued
                    | DownloadStatus::Downloading
                    | DownloadStatus::Paused
                    | DownloadStatus::Finalizing
            )
        })
        .cloned()
        .collect();
    let failed_jobs: Vec<DownloadJobSnapshot> = snapshot
        .iter()
        .filter(|j| matches!(j.status, DownloadStatus::Failed | DownloadStatus::Cancelled))
        .cloned()
        .collect();
    let completed_jobs: Vec<DownloadJobSnapshot> = snapshot
        .into_iter()
        .filter(|j| j.status == DownloadStatus::Completed)
        .collect();
    let offline_entries: std::rc::Rc<Vec<(VideoItem, OfflineEntryMeta)>> = {
        let mut seen_ids = HashSet::new();
        std::rc::Rc::new(
            completed_jobs
                .iter()
                .filter_map(|j| {
                    let p = j.path.as_ref().filter(|p| !p.is_empty())?;
                    if !seen_ids.insert(j.video.id.clone()) {
                        return None;
                    }
                    let sub = j.subtitle_path.as_ref().filter(|sp| !sp.is_empty()).map(|sp| {
                        (
                            sp.clone(),
                            j.subtitle_lang.clone().unwrap_or_else(|| "en".into()),
                        )
                    });
                    Some((j.video.clone(), (p.clone(), j.is_hls_bundle, sub)))
                })
                .collect(),
        )
    };
    let ui_lang = nav.settings.read().ui_language.clone();
    let downloads_dir = ctx.store.downloads_dir();
    let downloads_dir_display = downloads_dir.display().to_string();

    rsx! {
        div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 16px;",
            div {
                h1 { style: "font-size: 20px; font-weight: 700;", {crate::i18n::tr(&ui_lang, "Downloads")} }
                div { class: "card-sub", "{downloads_dir_display}" }
            }
            div { class: "row-gap",
                if !cfg!(any(target_os = "android", target_os = "ios")) {
                    button {
                        class: "btn",
                        onclick: move |_| open_folder(&downloads_dir),
                        IconFolder { size: 16 }
                        span { {crate::i18n::tr(&ui_lang, "Open folder")} }
                    }
                }
                button {
                    class: "btn",
                    onclick: {
                        let mgr = Arc::clone(&ctx.downloads);
                        move |_| jobs.set(mgr.snapshot())
                    },
                    IconRefresh { size: 16 }
                    span { {crate::i18n::tr(&ui_lang, "Refresh")} }
                }
            }
        }

        if let Some(err) = offline_err() {
            div { class: "status-box status-err", style: "padding: 8px 12px; margin-bottom: 12px;", "{err}" }
        }

        if active_jobs.is_empty() && failed_jobs.is_empty() && completed_jobs.is_empty() {
            div { class: "status-box", {crate::i18n::tr(&ui_lang, "No downloads yet.")} }
        } else {
            if !active_jobs.is_empty() {
                h2 { style: "font-size: 16px; font-weight: 700; margin-bottom: 10px;", {crate::i18n::tr(&ui_lang, "Active Queue")} }
                div { class: "download-list", style: "margin-bottom: 22px;",
                    for job in active_jobs.into_iter() {
                        {
                            let jid = job.id.clone();
                            let pct = (job.progress * 100.0).clamp(0.0, 100.0);
                            let label = status_label(&job, &ui_lang);
                            let size_str = format_bytes(job.downloaded_bytes);
                            let can_pause = matches!(job.status, DownloadStatus::Downloading | DownloadStatus::Queued);
                            let is_paused = job.status == DownloadStatus::Paused;
                            let title = if job.video.title.is_empty() {
                                job.video.id.clone()
                            } else {
                                job.video.title.clone()
                            };
                            rsx! {
                                div { class: "download-card", key: "act-{jid}",
                                    div { style: "flex: 1; min-width: 0;",
                                        div { class: "row-gap", style: "justify-content: space-between;",
                                            div { style: "font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;", "{title}" }
                                            span {
                                                style: "background: var(--btn-bg); padding: 2px 8px; border-radius: 999px; font-size: 12px;",
                                                "{job.mode} · {job.quality_label}"
                                            }
                                        }
                                        div { class: "card-sub", style: "margin-top: 4px;",
                                            span { "{label}" }
                                            span { "· {pct:.0}%" }
                                            span { "· {size_str}" }
                                            if job.total_segments > 0 {
                                                span { {format!("· {}/{} {}", job.completed_segments, job.total_segments, crate::i18n::tr(&ui_lang, "parts"))} }
                                            }
                                        }
                                        div { class: "progress-bar-outer",
                                            div {
                                                class: "progress-bar-inner",
                                                style: "width: {pct:.1}%;",
                                            }
                                        }
                                    }
                                    div { class: "row-gap",
                                        if can_pause {
                                            button {
                                                class: "btn",
                                                onclick: {
                                                    let mgr = Arc::clone(&ctx.downloads);
                                                    let id = jid.clone();
                                                    move |_| {
                                                        mgr.pause(&id);
                                                        jobs.set(mgr.snapshot());
                                                    }
                                                },
                                                IconPause { size: 16 }
                                                span { {crate::i18n::tr(&ui_lang, "Pause")} }
                                            }
                                        } else if is_paused {
                                            button {
                                                class: "btn btn-primary",
                                                onclick: {
                                                    let mgr = Arc::clone(&ctx.downloads);
                                                    let id = jid.clone();
                                                    move |_| {
                                                        mgr.resume(&id);
                                                        jobs.set(mgr.snapshot());
                                                    }
                                                },
                                                IconPlay { size: 16 }
                                                span { {crate::i18n::tr(&ui_lang, "Resume")} }
                                            }
                                        }
                                        button {
                                            class: "btn",
                                            onclick: {
                                                let mgr = Arc::clone(&ctx.downloads);
                                                let id = jid.clone();
                                                move |_| {
                                                    mgr.cancel(&id);
                                                    jobs.set(mgr.snapshot());
                                                }
                                            },
                                            IconClose { size: 15 }
                                            span { {crate::i18n::tr(&ui_lang, "Cancel")} }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !failed_jobs.is_empty() {
                {
                    let failed_ids: Vec<String> = failed_jobs.iter().map(|j| j.id.clone()).collect();
                    rsx! {
                        div { class: "row-gap", style: "justify-content: space-between; margin-bottom: 10px;",
                            h2 { style: "font-size: 16px; font-weight: 700;", {crate::i18n::tr(&ui_lang, "Failed / Cancelled")} }
                            div { class: "row-gap",
                                button {
                                    class: "btn btn-primary",
                                    onclick: {
                                        let mgr = Arc::clone(&ctx.downloads);
                                        let ids = failed_ids.clone();
                                        move |_| {
                                            for id in &ids {
                                                mgr.retry(id);
                                            }
                                            jobs.set(mgr.snapshot());
                                        }
                                    },
                                    IconRefresh { size: 15 }
                                    span { {crate::i18n::tr(&ui_lang, "Retry All")} }
                                }
                                button {
                                    class: "btn",
                                    onclick: {
                                        let mgr = Arc::clone(&ctx.downloads);
                                        move |_| {
                                            mgr.clear_finished_errors();
                                            jobs.set(mgr.snapshot());
                                        }
                                    },
                                    IconTrash { size: 15 }
                                    span { {crate::i18n::tr(&ui_lang, "Clear failed")} }
                                }
                            }
                        }
                    }
                }
                div { class: "download-list", style: "margin-bottom: 22px;",
                    for job in failed_jobs.into_iter() {
                        {
                            let jid = job.id.clone();
                            let label = status_label(&job, &ui_lang);
                            let size_str = format_bytes(job.downloaded_bytes);
                            let title = if job.video.title.is_empty() {
                                job.video.id.clone()
                            } else {
                                job.video.title.clone()
                            };
                            rsx! {
                                div { class: "download-card", key: "fail-{jid}",
                                    div { style: "flex: 1; min-width: 0;",
                                        div { class: "row-gap", style: "justify-content: space-between;",
                                            div { style: "font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;", "{title}" }
                                            span {
                                                style: "background: var(--btn-bg); padding: 2px 8px; border-radius: 999px; font-size: 12px;",
                                                "{job.mode} · {job.quality_label}"
                                            }
                                        }
                                        div { class: "card-sub", style: "margin-top: 4px;",
                                            span { "{label}" }
                                            if job.downloaded_bytes > 0 {
                                                span { "· {size_str}" }
                                            }
                                        }
                                    }
                                    div { class: "row-gap",
                                        button {
                                            class: "btn btn-primary",
                                            onclick: {
                                                let mgr = Arc::clone(&ctx.downloads);
                                                let id = jid.clone();
                                                move |_| {
                                                    mgr.retry(&id);
                                                    jobs.set(mgr.snapshot());
                                                }
                                            },
                                            IconRefresh { size: 15 }
                                            span { {crate::i18n::tr(&ui_lang, "Retry")} }
                                        }
                                        button {
                                            class: "btn",
                                            onclick: {
                                                let mgr = Arc::clone(&ctx.downloads);
                                                let id = jid.clone();
                                                move |_| {
                                                    mgr.remove(&id);
                                                    jobs.set(mgr.snapshot());
                                                }
                                            },
                                            IconTrash { size: 15 }
                                            span { {crate::i18n::tr(&ui_lang, "Delete")} }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !completed_jobs.is_empty() {
                h2 { style: "font-size: 16px; font-weight: 700; margin-bottom: 10px;", {crate::i18n::tr(&ui_lang, "Completed")} }
                div { class: "download-list",
                    for job in completed_jobs.into_iter() {
                        {
                            let jid = job.id.clone();
                            let title = if job.video.title.is_empty() {
                                job.video.id.clone()
                            } else {
                                job.video.title.clone()
                            };
                            let size_str = format_bytes(job.downloaded_bytes);
                            let path_opt = job.path.clone();
                            let is_hls_bundle = job.is_hls_bundle;
                            let sub = job
                                .subtitle_path
                                .as_ref()
                                .filter(|sp| !sp.is_empty())
                                .map(|sp| {
                                    (
                                        sp.clone(),
                                        job.subtitle_lang.clone().unwrap_or_else(|| "en".into()),
                                    )
                                });
                            let container_badge = if is_hls_bundle {
                                "HLS".to_string()
                            } else {
                                path_opt
                                    .as_deref()
                                    .and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()))
                                    .filter(|e| !e.is_empty())
                                    .map(|e| format!(".{e}"))
                                    .unwrap_or_else(|| {
                                        if job.mode == "audio" {
                                            ".m4a".to_string()
                                        } else {
                                            ".mp4".to_string()
                                        }
                                    })
                            };
                            let video = job.video.clone();
                            let entries = std::rc::Rc::clone(&offline_entries);
                            rsx! {
                                div { class: "download-card", key: "done-{jid}",
                                    div { class: "row-gap", style: "flex: 1; min-width: 0; flex-wrap: nowrap;",
                                        img {
                                            class: "notif-thumb",
                                            style: "width: 112px; height: 63px;",
                                            src: "{job.video.thumbnail}",
                                            loading: "lazy",
                                            decoding: "async",
                                        }
                                        div { style: "min-width: 0; flex: 1;",
                                            div { style: "font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;", "{title}" }
                                            div { class: "card-sub", style: "margin-top: 3px;",
                                                if !job.video.channel_name.is_empty() {
                                                    span { "{job.video.channel_name}" }
                                                    span { "·" }
                                                }
                                                span { "{job.quality_label}" }
                                                span { "· {container_badge}" }
                                                if let Some((_, ref lang)) = sub {
                                                    span { "• CC ({lang})" }
                                                }
                                                span { "· {size_str}" }
                                            }
                                        }
                                    }
                                    div { class: "row-gap",
                                        if let Some(path) = path_opt {
                                            {
                                                #[cfg(target_os = "android")]
                                                let share_btn = if !is_hls_bundle {
                                                    let dl_path = path.clone();
                                                    let share_lbl = crate::i18n::tr(&ui_lang, "Share");
                                                    rsx! {
                                                        button {
                                                            class: "btn",
                                                            title: "{share_lbl}",
                                                            onclick: move |_| {
                                                                let dl_p = Path::new(&dl_path);
                                                                crate::android::share_file(dl_p, infer_media_mime(dl_p));
                                                            },
                                                            IconShare { size: 15 }
                                                            span { "{share_lbl}" }
                                                        }
                                                    }
                                                } else {
                                                    rsx! {}
                                                };
                                                #[cfg(not(target_os = "android"))]
                                                let share_btn = rsx! {};
                                                rsx! {
                                                    button {
                                                        class: "btn btn-primary",
                                                        onclick: {
                                                            let missing_prefix = crate::i18n::tr(&ui_lang, "Downloaded file is missing on disk").to_string();
                                                            move |_| {
                                                                if !Path::new(&path).exists() {
                                                                    offline_err.set(Some(format!(
                                                                        "{missing_prefix}: {path}"
                                                                    )));
                                                                    return;
                                                                }
                                                                offline_err.set(None);
                                                                let vid = video.id.clone();
                                                                let clicked_meta: OfflineEntryMeta = (
                                                                    path.clone(),
                                                                    is_hls_bundle,
                                                                    sub.clone(),
                                                                );
                                                                let mut queue_entries = (*entries).clone();
                                                                let idx = if let Some(pos) =
                                                                    queue_entries.iter().position(|(v, _)| v.id == vid)
                                                                {
                                                                    queue_entries[pos] = (video.clone(), clicked_meta);
                                                                    pos
                                                                } else {
                                                                    queue_entries.push((video.clone(), clicked_meta));
                                                                    queue_entries.len() - 1
                                                                };
                                                                player.set_offline_queue(queue_entries, idx);
                                                                player.open_offline(
                                                                    video.clone(),
                                                                    path.clone(),
                                                                    is_hls_bundle,
                                                                    sub.clone(),
                                                                );
                                                                nav.navigate(Route::watch(vid, None));
                                                            }
                                                        },
                                                        IconPlay { size: 16 }
                                                        span { {crate::i18n::tr(&ui_lang, "Play Offline")} }
                                                    }
                                                    {share_btn}
                                                }
                                            }
                                        }
                                        button {
                                            class: "btn",
                                            onclick: {
                                                let mgr = Arc::clone(&ctx.downloads);
                                                let id = jid.clone();
                                                move |_| {
                                                    mgr.remove(&id);
                                                    jobs.set(mgr.snapshot());
                                                }
                                            },
                                            IconTrash { size: 15 }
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
