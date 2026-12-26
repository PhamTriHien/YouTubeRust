use crate::state::{
    AppEvent, AppServices, Route, normalize_youtube_input, resolved_url_to_route,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use yt_core::innertube::parse_youtube_url;
use yt_core::{AuthSession, SearchFilter, StudioOAuthTokens};
use yt_services::{InstalledAction, ReleaseInfo, UpdateCheckOutcome, UpdateProgress, UpdateStage};
use yt_store::SavedAccount;

static PLAYLISTS_REFRESH_SEQ: AtomicU64 = AtomicU64::new(0);
static SUBS_REFRESH_SEQ: AtomicU64 = AtomicU64::new(0);
static SEARCH_HIST_REFRESH_SEQ: AtomicU64 = AtomicU64::new(0);
static RESOLVE_NAV_SEQ: AtomicU64 = AtomicU64::new(0);

static UPDATE_CHECKING: AtomicBool = AtomicBool::new(false);
static UPDATE_FORCE_BANNER: AtomicBool = AtomicBool::new(false);
static UPDATE_DOWNLOADING: AtomicBool = AtomicBool::new(false);

pub fn saved_account_display(acc: &SavedAccount) -> (String, String, Option<String>) {
    let info = acc.session.account.as_ref();
    let name = info
        .map(|a| a.name.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            acc.session
                .channels
                .iter()
                .find(|c| c.selected)
                .map(|c| c.name.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "YouTube account".to_string());
    let subtitle = info
        .and_then(|a| a.email.as_deref().or(a.handle.as_deref()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_default();
    let avatar = info
        .and_then(|a| a.avatar.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (name, subtitle, avatar)
}

pub fn format_progress_text(lang: &str, p: &UpdateProgress) -> String {
    match p.stage {
        UpdateStage::Downloading => match p.total_bytes {
            Some(total) if total > 0 => {
                let pct = ((p.downloaded_bytes.saturating_mul(100)) / total).min(100);
                format!("{} {pct}%", crate::i18n::tr(lang, "Downloading..."))
            }
            _ => {
                let mb = p.downloaded_bytes as f64 / (1024.0 * 1024.0);
                format!("{} {mb:.1} MB", crate::i18n::tr(lang, "Downloading..."))
            }
        },
        UpdateStage::Verifying => crate::i18n::tr(lang, "Verifying...").to_string(),
        UpdateStage::Extracting | UpdateStage::Installing => {
            crate::i18n::tr(lang, "Restarting to update...").to_string()
        }
    }
}

fn flush_outgoing_active_to_vault(svc: &AppServices) {
    if svc.yt.is_signed_in() {
        let cur = svc.yt.auth_session();
        let studio = svc.yt.studio_oauth();
        let _ = svc.store.account_sync_active(Some(&cur), studio.as_ref());
    }
}

fn sync_client_auth_to_vault(svc: &AppServices) {
    let sess = svc.yt.auth_session();
    let signed = svc.yt.is_signed_in();
    let studio = svc.yt.studio_oauth();
    let _ = svc
        .store
        .account_sync_active(if signed { Some(&sess) } else { None }, studio.as_ref());
}

fn apply_active_swap(svc: &AppServices, target: Option<&SavedAccount>, clear_feed: bool) {
    svc.uploads
        .on_account_changed(target.map(|a| a.id.as_str()));
    svc.yt.swap_account_session(
        target.map(|a| a.session.clone()),
        target.and_then(|a| a.studio_oauth.clone()),
    );
    svc.sync_caption_cookie();
    svc.store.clear_caches();
    if clear_feed {
        svc.clear_feed_snapshots();
    }
    svc.emit(AppEvent::UnseenNotifs(0));
    svc.emit(AppEvent::ActiveUploads(svc.uploads.active_count()));
    svc.emit(AppEvent::AuthSwapped {
        account_id: target.map(|a| a.id.clone()),
        clear_feed,
    });
}

async fn run_post_switch_sync(svc: &AppServices, verify_web: bool) {
    let expected_gen = svc.yt.auth_generation();
    if verify_web && svc.yt.has_web_auth() {
        let _ = svc.yt.verify_web_session().await;
        if svc.yt.auth_generation() != expected_gen {
            return;
        }
        if svc.yt.take_auth_dirty() {
            sync_client_auth_to_vault(svc);
            svc.sync_caption_cookie();
            svc.emit(AppEvent::AuthRefreshed);
        }
    }
    if svc.yt.auth_generation() != expected_gen {
        return;
    }
    if svc.yt.has_web_auth() {
        let (notif_res, ()) = tokio::join!(
            svc.yt.unseen_notification_count(),
            fetch_all_cloud_lists(svc),
        );
        if svc.yt.auth_generation() == expected_gen
            && let Ok(count) = notif_res
        {
            svc.emit(AppEvent::UnseenNotifs(count));
        }
        return;
    }
    if svc.yt.is_signed_in() {
        fetch_all_cloud_lists(svc).await;
    }
}

pub fn switch_to_account(svc: &AppServices, account_id: String) {
    let svc = svc.clone();
    svc.rt.clone().spawn(async move {
        flush_outgoing_active_to_vault(&svc);
        let Some((target, _vault)) = svc.store.account_switch(&account_id) else {
            svc.emit(AppEvent::Toast {
                text: "Account not found".to_string(),
                is_error: true,
            });
            return;
        };
        apply_active_swap(&svc, Some(&target), true);
        run_post_switch_sync(&svc, true).await;
    });
}

pub fn activate_new_account(
    svc: &AppServices,
    session: AuthSession,
    studio_oauth: Option<StudioOAuthTokens>,
    merge_into_active: bool,
) {
    let svc = svc.clone();
    svc.rt.clone().spawn(async move {
        if !merge_into_active {
            flush_outgoing_active_to_vault(&svc);
        }
        let (new_id, vault) =
            svc.store
                .account_upsert_and_activate(session, studio_oauth, merge_into_active);
        let target = vault.accounts.iter().find(|a| a.id == new_id).cloned();
        apply_active_swap(&svc, target.as_ref(), !merge_into_active);
        if svc.yt.is_signed_in() {
            run_post_switch_sync(&svc, false).await;
        }
    });
}

pub fn sign_out_account(svc: &AppServices, account_id: String) {
    let svc = svc.clone();
    svc.rt.clone().spawn(async move {
        let before = svc.store.accounts_vault_load();
        let was_active = before.active_id.as_deref() == Some(account_id.as_str());
        if !was_active {
            flush_outgoing_active_to_vault(&svc);
        }
        let (removed, next_active, _vault) = svc.store.account_remove(&account_id);
        if let Some(rem) = removed {
            svc.yt
                .revoke_session_tokens(&rem.session, rem.studio_oauth.as_ref())
                .await;
        }
        if was_active {
            apply_active_swap(&svc, next_active.as_ref(), true);
            if next_active.is_some() {
                run_post_switch_sync(&svc, true).await;
            }
        } else {
            svc.emit(AppEvent::AuthRefreshed);
        }
    });
}

pub fn sign_out_all_accounts(svc: &AppServices) {
    let svc = svc.clone();
    svc.rt.clone().spawn(async move {
        let (removed_all, _vault) = svc.store.account_clear_all();
        for rem in &removed_all {
            svc.yt
                .revoke_session_tokens(&rem.session, rem.studio_oauth.as_ref())
                .await;
        }
        apply_active_swap(&svc, None, true);
    });
}

pub fn switch_brand_channel(svc: &AppServices, page_id: Option<String>, session_index: u32) {
    let svc = svc.clone();
    svc.rt.clone().spawn(async move {
        match svc.yt.switch_channel(page_id, session_index).await {
            Ok(_) => {
                svc.yt.clear_stream_cache();
                svc.yt.clear_page_cache();
                svc.store.clear_caches();
                svc.clear_feed_snapshots();
                svc.sync_caption_cookie();
                sync_client_auth_to_vault(&svc);
                let active_id = svc.store.accounts_vault_load().active_id;
                svc.emit(AppEvent::UnseenNotifs(0));
                svc.emit(AppEvent::AuthSwapped {
                    account_id: active_id,
                    clear_feed: true,
                });
                run_post_switch_sync(&svc, false).await;
            }
            Err(err) => {
                svc.emit(AppEvent::Toast {
                    text: err.to_string(),
                    is_error: true,
                });
            }
        }
    });
}

pub fn disconnect_web(svc: &AppServices) {
    let svc = svc.clone();
    svc.rt.clone().spawn(async move {
        match svc.yt.disconnect_web().await {
            Ok(()) => {
                svc.yt.clear_stream_cache();
                svc.store.clear_caches();
                svc.sync_caption_cookie();
                sync_client_auth_to_vault(&svc);
                svc.emit(AppEvent::UnseenNotifs(0));
                svc.emit(AppEvent::AuthRefreshed);
            }
            Err(err) => {
                svc.emit(AppEvent::Toast {
                    text: err.to_string(),
                    is_error: true,
                });
            }
        }
    });
}

pub fn disconnect_tv(svc: &AppServices) {
    let svc = svc.clone();
    svc.rt.clone().spawn(async move {
        match svc.yt.disconnect_tv().await {
            Ok(()) => {
                svc.yt.clear_stream_cache();
                sync_client_auth_to_vault(&svc);
                svc.emit(AppEvent::AuthRefreshed);
            }
            Err(err) => {
                svc.emit(AppEvent::Toast {
                    text: err.to_string(),
                    is_error: true,
                });
            }
        }
    });
}

async fn fetch_cloud_subscriptions(svc: &AppServices) {
    let seq = SUBS_REFRESH_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let expected_gen = svc.yt.auth_generation();
    if !svc.yt.is_signed_in() {
        svc.emit(AppEvent::CloudSubscriptions(Vec::new()));
        return;
    }
    match svc.yt.subscribed_channels().await {
        Ok(channels) => {
            if svc.yt.auth_generation() == expected_gen
                && SUBS_REFRESH_SEQ.load(Ordering::SeqCst) == seq
            {
                svc.emit(AppEvent::CloudSubscriptions(channels));
            }
        }
        Err(err) => {
            tracing::debug!(error = %err, "failed to refresh cloud subscriptions");
        }
    }
}

async fn fetch_cloud_playlists(svc: &AppServices) {
    let seq = PLAYLISTS_REFRESH_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let expected_gen = svc.yt.auth_generation();
    if !svc.yt.is_signed_in() {
        svc.emit(AppEvent::CloudPlaylists {
            owned: Vec::new(),
            saved: Vec::new(),
        });
        return;
    }
    match svc.yt.remote_playlists_detailed().await {
        Ok(snap) => {
            if svc.yt.auth_generation() == expected_gen
                && PLAYLISTS_REFRESH_SEQ.load(Ordering::SeqCst) == seq
            {
                svc.emit(AppEvent::CloudPlaylists {
                    owned: snap.owned,
                    saved: snap.saved,
                });
            }
        }
        Err(err) => {
            tracing::debug!(error = %err, "failed to refresh cloud playlists");
        }
    }
}

async fn fetch_cloud_search_history(svc: &AppServices) {
    let seq = SEARCH_HIST_REFRESH_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let expected_gen = svc.yt.auth_generation();
    if !svc.yt.is_signed_in() {
        svc.emit(AppEvent::CloudSearchHistory(Vec::new()));
        return;
    }
    match svc.yt.remote_search_history().await {
        Ok(queries) => {
            if svc.yt.auth_generation() == expected_gen
                && SEARCH_HIST_REFRESH_SEQ.load(Ordering::SeqCst) == seq
            {
                svc.emit(AppEvent::CloudSearchHistory(queries));
            }
        }
        Err(err) => {
            tracing::debug!(error = %err, "failed to refresh cloud search history");
        }
    }
}

async fn fetch_all_cloud_lists(svc: &AppServices) {
    futures_util::join!(
        fetch_cloud_playlists(svc),
        fetch_cloud_subscriptions(svc),
        fetch_cloud_search_history(svc),
    );
}

pub fn refresh_cloud_subscriptions(svc: &AppServices) {
    let svc = svc.clone();
    svc.rt.clone().spawn(async move {
        fetch_cloud_subscriptions(&svc).await;
    });
}

pub fn refresh_cloud_playlists(svc: &AppServices) {
    let svc = svc.clone();
    svc.rt.clone().spawn(async move {
        fetch_cloud_playlists(&svc).await;
    });
}

pub fn refresh_cloud_search_history(svc: &AppServices) {
    let svc = svc.clone();
    svc.rt.clone().spawn(async move {
        fetch_cloud_search_history(&svc).await;
    });
}

pub fn refresh_all_cloud_lists(svc: &AppServices) {
    let svc = svc.clone();
    svc.rt.clone().spawn(async move {
        fetch_all_cloud_lists(&svc).await;
    });
}

pub fn check_updates_now(svc: &AppServices, manual: bool) {
    if UPDATE_DOWNLOADING.load(Ordering::Acquire) {
        return;
    }
    if manual {
        UPDATE_FORCE_BANNER.store(true, Ordering::Release);
    }
    if UPDATE_CHECKING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    let svc = svc.clone();
    svc.rt.clone().spawn(async move {
        let res = svc.services.check_for_update().await;
        let should_force = manual || UPDATE_FORCE_BANNER.swap(false, Ordering::AcqRel);
        UPDATE_CHECKING.store(false, Ordering::Release);
        if UPDATE_DOWNLOADING.load(Ordering::Acquire) {
            return;
        }
        match res {
            Ok(UpdateCheckOutcome::UpdateAvailable(rel)) => {
                if should_force {
                    let _ = svc.apply_settings(|st| st.skipped_update_version = None);
                }
                svc.emit(AppEvent::UpdateCheckResult(Ok(
                    UpdateCheckOutcome::UpdateAvailable(rel),
                )));
            }
            Ok(outcome @ UpdateCheckOutcome::UpToDate { .. }) => {
                svc.emit(AppEvent::UpdateCheckResult(Ok(outcome)));
            }
            Err(err) => {
                if should_force {
                    svc.emit(AppEvent::UpdateCheckResult(Err(err.to_string())));
                } else {
                    tracing::debug!(error = %err, "automatic update check failed");
                }
            }
        }
    });
}

pub fn trigger_install_update(svc: &AppServices, release: ReleaseInfo) {
    if release.asset_url.is_none() {
        let svc = svc.clone();
        let url = release.html_url;
        svc.rt.clone().spawn_blocking(move || {
            if let Err(err) = open::that_detached(&url) {
                svc.emit(AppEvent::Toast {
                    text: err.to_string(),
                    is_error: true,
                });
            }
        });
        return;
    }
    if UPDATE_DOWNLOADING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    svc.emit(AppEvent::UpdateProgress(UpdateProgress {
        stage: UpdateStage::Downloading,
        downloaded_bytes: 0,
        total_bytes: release.asset_size,
    }));

    let svc = svc.clone();
    svc.rt.clone().spawn(async move {
        let updates_dir = svc.store.updates_dir();
        let svc_prog = svc.clone();
        let dl_res = svc
            .services
            .download_and_verify_update(&release, &updates_dir, move |p| {
                svc_prog.emit(AppEvent::UpdateProgress(p));
            })
            .await;

        let downloaded_path = match dl_res {
            Ok(path) => path,
            Err(err) => {
                UPDATE_DOWNLOADING.store(false, Ordering::Release);
                svc.emit(AppEvent::UpdateInstallDone(Err(err.to_string())));
                return;
            }
        };

        svc.emit(AppEvent::UpdateProgress(UpdateProgress {
            stage: UpdateStage::Installing,
            downloaded_bytes: release.asset_size.unwrap_or(0),
            total_bytes: release.asset_size,
        }));

        let rel_apply = release.clone();
        let apply_res = tokio::task::spawn_blocking(move || {
            yt_services::apply_downloaded_update(&downloaded_path, &rel_apply, &updates_dir)
        })
        .await;

        UPDATE_DOWNLOADING.store(false, Ordering::Release);

        let action = match apply_res {
            Ok(Ok(act)) => act,
            Ok(Err(err)) => {
                svc.emit(AppEvent::UpdateInstallDone(Err(err.to_string())));
                return;
            }
            Err(err) => {
                svc.emit(AppEvent::UpdateInstallDone(Err(err.to_string())));
                return;
            }
        };

        svc.emit(AppEvent::UpdateInstallDone(Ok(action.clone())));

        match action {
            InstalledAction::WindowsSwapScheduled { .. }
            | InstalledAction::LinuxReplacedRestart => {
                svc.store.checkpoint_wal();
                tokio::time::sleep(Duration::from_millis(250)).await;
                std::process::exit(0);
            }
            InstalledAction::DownloadedFile {
                path, open_with_os, ..
            } => {
                if open_with_os
                    && let Err(err) = open::that_detached(&path)
                {
                    svc.emit(AppEvent::Toast {
                        text: err.to_string(),
                        is_error: true,
                    });
                }
            }
        }
    });
}

pub fn spawn_background_loops(svc: AppServices) {
    svc.sync_caption_cookie();

    {
        let updates_dir = svc.store.updates_dir();
        svc.rt
            .spawn_blocking(move || yt_services::cleanup_old_update_files(&updates_dir));
    }

    if svc.yt.is_signed_in() {
        let svc_boot = svc.clone();
        svc.rt.clone().spawn(async move {
            run_post_switch_sync(&svc_boot, true).await;
        });
    }

    {
        let svc_upd = svc.clone();
        svc.rt.clone().spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            loop {
                if svc_upd.store.settings_snapshot().auto_check_updates {
                    check_updates_now(&svc_upd, false);
                }
                tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
            }
        });
    }

    {
        let svc_sync = svc.clone();
        svc.rt.clone().spawn(async move {
            let mut ticks = 0u32;
            let mut last_saved_sts: Option<(u64, u64)> = svc_sync.yt.cached_signature_timestamp();
            let mut last_active_uploads = svc_sync.uploads.active_count();
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                ticks = ticks.wrapping_add(1);

                let _ = svc_sync.yt.refresh_tv_token_if_expiring(300).await;
                let session_expired = svc_sync.yt.take_session_expired_notice();
                let auth_dirty = svc_sync.yt.take_auth_dirty();
                let studio_dirty = svc_sync.yt.take_studio_oauth_dirty();
                if session_expired || auth_dirty || studio_dirty {
                    sync_client_auth_to_vault(&svc_sync);
                    svc_sync.sync_caption_cookie();
                    svc_sync.emit(AppEvent::AuthRefreshed);
                }
                if session_expired {
                    let lang = svc_sync.store.settings_snapshot().ui_language.clone();
                    svc_sync.emit(AppEvent::Toast {
                        text: crate::i18n::tr(
                            &lang,
                            "YouTube session expired — please sign in again",
                        )
                        .to_string(),
                        is_error: true,
                    });
                }

                let cur_sts = svc_sync.yt.cached_signature_timestamp();
                if cur_sts != last_saved_sts
                    && let Some((sts, ts)) = cur_sts
                {
                    svc_sync
                        .store
                        .kv_set("sts_cache_v1", &format!("{sts}:{ts}"));
                    last_saved_sts = cur_sts;
                }

                let up_cnt = svc_sync.uploads.active_count();
                if up_cnt != last_active_uploads {
                    last_active_uploads = up_cnt;
                    svc_sync.emit(AppEvent::ActiveUploads(up_cnt));
                }

                if ticks.is_multiple_of(18) && svc_sync.yt.has_web_auth() {
                    let auth_gen = svc_sync.yt.auth_generation();
                    if let Ok(count) = svc_sync.yt.unseen_notification_count().await
                        && svc_sync.yt.auth_generation() == auth_gen
                    {
                        svc_sync.emit(AppEvent::UnseenNotifs(count));
                    }
                }
            }
        });
    }

    {
        let svc_dl = svc.clone();
        svc.rt.clone().spawn(async move {
            let mut rx = svc_dl.downloads.subscribe();
            svc_dl.emit(AppEvent::DownloadsChanged(svc_dl.downloads.snapshot()));
            while rx.changed().await.is_ok() {
                svc_dl.emit(AppEvent::DownloadsChanged(svc_dl.downloads.snapshot()));
            }
        });
    }

    {
        let svc_up = svc.clone();
        svc.rt.clone().spawn(async move {
            let mut rx = svc_up.uploads.subscribe();
            let snap = svc_up.uploads.snapshot();
            svc_up.emit(AppEvent::ActiveUploads(svc_up.uploads.active_count()));
            svc_up.emit(AppEvent::UploadsChanged(snap));
            while rx.changed().await.is_ok() {
                let snap = svc_up.uploads.snapshot();
                svc_up.emit(AppEvent::ActiveUploads(svc_up.uploads.active_count()));
                svc_up.emit(AppEvent::UploadsChanged(snap));
            }
        });
    }
}

pub fn resolve_and_navigate(
    svc: &AppServices,
    raw_input: String,
    current_filter: SearchFilter,
) {
    let trimmed = raw_input.trim().to_string();
    if trimmed.is_empty() {
        return;
    }
    let seq = RESOLVE_NAV_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some(normalized) = normalize_youtube_input(&trimmed) {
        if let Some(resolved) = parse_youtube_url(&normalized) {
            svc.emit(AppEvent::Navigate(resolved_url_to_route(resolved)));
            return;
        }
        let svc = svc.clone();
        svc.rt.clone().spawn(async move {
            match svc.yt.resolve_url(&normalized).await {
                Ok(resolved) => {
                    if RESOLVE_NAV_SEQ.load(Ordering::SeqCst) == seq {
                        svc.emit(AppEvent::Navigate(resolved_url_to_route(resolved)));
                    }
                }
                Err(_) => {
                    if RESOLVE_NAV_SEQ.load(Ordering::SeqCst) == seq {
                        svc.emit(AppEvent::Navigate(Route::Search {
                            query: trimmed,
                            filter: current_filter,
                        }));
                    }
                }
            }
        });
        return;
    }

    svc.emit(AppEvent::Navigate(Route::Search {
        query: trimmed,
        filter: current_filter,
    }));
}
