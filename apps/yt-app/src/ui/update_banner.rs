use crate::i18n::tr;
use crate::state::{AppContext, NavState, PlayerState, Route, UpdateState};
use crate::ui::icons::*;
use dioxus::prelude::*;
use yt_services::{InstalledAction, ReleaseInfo, UpdateCheckOutcome, UpdateProgress, UpdateStage};

pub fn format_progress_text(lang: &str, prog: &UpdateProgress) -> String {
    match prog.stage {
        UpdateStage::Downloading => match prog.total_bytes {
            Some(total) if total > 0 => {
                let pct = ((prog.downloaded_bytes.saturating_mul(100)) / total).min(100);
                format!("{} {pct}%", tr(lang, "Downloading..."))
            }
            _ => {
                let mb = prog.downloaded_bytes as f64 / (1024.0 * 1024.0);
                format!("{} {mb:.1} MB", tr(lang, "Downloading..."))
            }
        },
        UpdateStage::Verifying => tr(lang, "Verifying...").to_string(),
        UpdateStage::Extracting | UpdateStage::Installing => {
            tr(lang, "Restarting to update...").to_string()
        }
    }
}

fn open_path_with_os(path: &std::path::Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android"), not(target_os = "ios")))]
    {
        std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = path;
        Ok(())
    }
}

pub fn check_updates_now(ctx: AppContext, mut update: UpdateState, force_show_banner: bool) {
    if *update.downloading.peek() {
        return;
    }
    if *update.checking.peek() {
        if force_show_banner {
            update.pending_force_banner.set(true);
        }
        return;
    }
    update.checking.set(true);
    update.pending_force_banner.set(force_show_banner);
    update.error.set(None);
    spawn(async move {
        let res = ctx.services.check_for_update().await;
        let should_force_banner = force_show_banner || *update.pending_force_banner.peek();
        update.pending_force_banner.set(false);
        match res {
            Ok(UpdateCheckOutcome::UpdateAvailable(rel)) => {
                let checked_at = chrono::Local::now().format("%H:%M").to_string();
                update.last_checked.set(Some(checked_at));
                if !*update.downloading.peek() {
                    if should_force_banner {
                        let _ = ctx.apply_settings(|st| st.skipped_update_version = None);
                        update.banner_dismissed.set(false);
                    } else {
                        let skipped = ctx
                            .store
                            .settings_snapshot()
                            .skipped_update_version
                            .as_deref()
                            == Some(rel.version.as_str());
                        update.banner_dismissed.set(skipped);
                    }
                    update.available.set(Some(rel));
                    update.status_message.set(None);
                    update.error.set(None);
                }
            }
            Ok(UpdateCheckOutcome::UpToDate { .. }) => {
                let checked_at = chrono::Local::now().format("%H:%M").to_string();
                update.last_checked.set(Some(checked_at));
                if !*update.downloading.peek() {
                    update.available.set(None);
                    update.banner_dismissed.set(false);
                    update.status_message.set(None);
                    update.error.set(None);
                }
            }
            Err(err) => {
                if !*update.downloading.peek() {
                    update.error.set(Some(err.to_string()));
                }
            }
        }
        update.checking.set(false);
    });
}

pub fn trigger_install_update(
    ctx: AppContext,
    mut update: UpdateState,
    release: ReleaseInfo,
    ui_lang: String,
) {
    if *update.downloading.peek() {
        return;
    }
    if release.asset_url.is_none() {
        crate::ui::shell::open_external_url(&release.html_url);
        return;
    }

    update.downloading.set(true);
    update.error.set(None);
    update.status_message.set(None);
    update.progress.set(Some(UpdateProgress {
        stage: yt_services::UpdateStage::Downloading,
        downloaded_bytes: 0,
        total_bytes: release.asset_size,
    }));

    spawn(async move {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UpdateProgress>();
        let updates_dir = ctx.store.updates_dir();
        let services = ctx.services.clone();
        let rel_dl = release.clone();

        let dl_fut = services.download_and_verify_update(&rel_dl, &updates_dir, move |p| {
            let _ = tx.send(p);
        });
        let progress_fut = async {
            while let Some(p) = rx.recv().await {
                update.progress.set(Some(p));
            }
        };
        let (dl_res, ()) = futures_util::join!(dl_fut, progress_fut);

        let downloaded_path = match dl_res {
            Ok(p) => p,
            Err(err) => {
                update.downloading.set(false);
                update.progress.set(None);
                update.error.set(Some(err.to_string()));
                return;
            }
        };

        update.progress.set(Some(UpdateProgress {
            stage: UpdateStage::Installing,
            downloaded_bytes: release.asset_size.unwrap_or(0),
            total_bytes: release.asset_size,
        }));

        let apply_res = tokio::task::spawn_blocking(move || {
            yt_services::apply_downloaded_update(&downloaded_path, &release, &updates_dir)
        })
        .await;

        let action = match apply_res {
            Ok(Ok(act)) => act,
            Ok(Err(err)) => {
                update.downloading.set(false);
                update.progress.set(None);
                update.error.set(Some(err.to_string()));
                return;
            }
            Err(err) => {
                update.downloading.set(false);
                update.progress.set(None);
                update.error.set(Some(err.to_string()));
                return;
            }
        };

        match action {
            InstalledAction::WindowsSwapScheduled { .. } | InstalledAction::LinuxReplacedRestart => {
                update
                    .status_message
                    .set(Some(tr(&ui_lang, "Restarting to update...").to_string()));
                update.downloading.set(false);
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                std::process::exit(0);
            }
            InstalledAction::DownloadedFile {
                path,
                needs_android_install,
                open_with_os,
            } => {
                update.downloading.set(false);
                if needs_android_install {
                    #[cfg(target_os = "android")]
                    {
                        match crate::android::install_apk(&path) {
                            Ok(()) => update
                                .status_message
                                .set(Some(tr(&ui_lang, "Opening installer...").to_string())),
                            Err(err) => update.error.set(Some(err)),
                        }
                    }
                    #[cfg(not(target_os = "android"))]
                    {
                        update
                            .status_message
                            .set(Some(format!("{}: {}", tr(&ui_lang, "Update ready"), path.display())));
                    }
                } else if open_with_os {
                    match open_path_with_os(&path) {
                        Ok(()) => update
                            .status_message
                            .set(Some(tr(&ui_lang, "Opening installer...").to_string())),
                        Err(err) => update.error.set(Some(err)),
                    }
                } else {
                    update
                        .status_message
                        .set(Some(format!("{}: {}", tr(&ui_lang, "Update ready"), path.display())));
                }
            }
        }
    });
}

#[component]
pub fn UpdateBanner() -> Element {
    let ctx = use_context::<AppContext>();
    let mut nav = use_context::<NavState>();
    let player = use_context::<PlayerState>();
    let mut update = use_context::<UpdateState>();

    if *player.is_fullscreen.read() || matches!(nav.current(), Route::Shorts { .. }) {
        return rsx! {};
    }
    if (update.banner_dismissed)() {
        return rsx! {};
    }
    let Some(rel) = (update.available)() else {
        return rsx! {};
    };

    let ui_lang = nav.settings.read().ui_language.clone();
    let downloading = (update.downloading)();
    let prog = (update.progress)();
    let err_msg = (update.error)();
    let status_msg = (update.status_message)();
    let frac = prog.as_ref().and_then(|p| {
        p.total_bytes
            .filter(|&t| t > 0)
            .map(|t| (p.downloaded_bytes as f64 / t as f64).clamp(0.0, 1.0))
    });
    let version_label = format!("v{}", rel.version);
    let primary_label = if downloading {
        prog.as_ref()
            .map(|p| format_progress_text(&ui_lang, p))
            .unwrap_or_else(|| tr(&ui_lang, "Downloading...").to_string())
    } else if rel.asset_url.is_some() {
        tr(&ui_lang, "Update now").to_string()
    } else {
        tr(&ui_lang, "Open release page").to_string()
    };

    rsx! {
        div { class: "update-banner",
            div { class: "update-banner-main",
                IconDownload { size: 17 }
                div { class: "update-banner-text",
                    div { class: "update-banner-title",
                        span { {tr(&ui_lang, "Update available")} }
                        span { class: "account-badge", "{version_label}" }
                    }
                    if let Some(err) = err_msg {
                        div { class: "card-sub", style: "color: var(--err-text);", "{err}" }
                    } else if let Some(msg) = status_msg {
                        div { class: "card-sub", "{msg}" }
                    } else if let Some(p) = &prog {
                        div { class: "card-sub", {format_progress_text(&ui_lang, p)} }
                    }
                }
            }
            if downloading && let Some(frac) = frac {
                div { class: "update-progress",
                    div {
                        class: "update-progress-bar",
                        style: format!("width: 100%; transform: scaleX({frac:.4}); transform-origin: left center;"),
                    }
                }
            }
            div { class: "row-gap", style: "flex-shrink: 0;",
                button {
                    class: "btn btn-primary",
                    r#type: "button",
                    disabled: downloading,
                    onclick: {
                        let ctx = ctx.clone();
                        let rel = rel.clone();
                        let lang = ui_lang.clone();
                        move |_| trigger_install_update(ctx.clone(), update, rel.clone(), lang.clone())
                    },
                    "{primary_label}"
                }
                if !downloading {
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: {
                            let ctx = ctx.clone();
                            let ver = rel.version.clone();
                            move |_| {
                                let next = ctx.apply_settings(|st| {
                                    st.skipped_update_version = Some(ver.clone());
                                });
                                nav.settings.set(next);
                                update.banner_dismissed.set(true);
                            }
                        },
                        {tr(&ui_lang, "Skip")}
                    }
                }
            }
        }
    }
}
