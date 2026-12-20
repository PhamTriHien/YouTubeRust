use crate::state::AuthState;
use dioxus::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};
use yt_core::{RemotePlaylistsSnapshot, YtClient};

static REFRESH_SEQ: AtomicU64 = AtomicU64::new(0);
static SUBS_REFRESH_SEQ: AtomicU64 = AtomicU64::new(0);
static SEARCH_HIST_SEQ: AtomicU64 = AtomicU64::new(0);

pub async fn refresh_cloud_playlists(
    yt: &YtClient,
    mut auth: AuthState,
) -> Result<RemotePlaylistsSnapshot, String> {
    let seq = REFRESH_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let expected_gen = yt.auth_generation();
    if !yt.is_signed_in() {
        auth.clear_cloud_playlists();
        return Ok(RemotePlaylistsSnapshot::default());
    }
    auth.cloud_playlists_loading.set(true);
    auth.cloud_playlists_error.set(None);

    let res = yt.remote_playlists_detailed().await;
    if yt.auth_generation() != expected_gen || REFRESH_SEQ.load(Ordering::SeqCst) != seq {
        return Ok(RemotePlaylistsSnapshot::default());
    }
    match res {
        Ok(snap) => {
            auth.cloud_owned_playlists.set(snap.owned.clone());
            auth.cloud_saved_playlists.set(snap.saved.clone());
            auth.cloud_playlists_loading.set(false);
            Ok(snap)
        }
        Err(e) => {
            let msg = e.to_string();
            auth.cloud_playlists_error.set(Some(msg.clone()));
            auth.cloud_playlists_loading.set(false);
            Err(msg)
        }
    }
}

pub async fn refresh_cloud_subscriptions(
    yt: &YtClient,
    mut auth: AuthState,
) -> Result<Vec<yt_core::ChannelItem>, String> {
    let seq = SUBS_REFRESH_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let expected_gen = yt.auth_generation();
    if !yt.is_signed_in() {
        auth.cloud_subscriptions.write().clear();
        auth.cloud_subscriptions_loading.set(false);
        auth.cloud_subscriptions_error.set(None);
        return Ok(Vec::new());
    }
    auth.cloud_subscriptions_loading.set(true);
    auth.cloud_subscriptions_error.set(None);

    let res = yt.subscribed_channels().await;
    if yt.auth_generation() != expected_gen || SUBS_REFRESH_SEQ.load(Ordering::SeqCst) != seq {
        return Ok(Vec::new());
    }
    match res {
        Ok(channels) => {
            auth.cloud_subscriptions.set(channels.clone());
            auth.cloud_subscriptions_loading.set(false);
            Ok(channels)
        }
        Err(e) => {
            let msg = e.to_string();
            auth.cloud_subscriptions_error.set(Some(msg.clone()));
            auth.cloud_subscriptions_loading.set(false);
            Err(msg)
        }
    }
}

pub async fn refresh_cloud_search_history(
    yt: &YtClient,
    mut auth: AuthState,
) -> Result<Vec<String>, String> {
    let seq = SEARCH_HIST_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let expected_gen = yt.auth_generation();
    if !yt.is_signed_in() {
        auth.cloud_search_history.write().clear();
        return Ok(Vec::new());
    }
    let res = yt.remote_search_history().await;
    if yt.auth_generation() != expected_gen || SEARCH_HIST_SEQ.load(Ordering::SeqCst) != seq {
        return Ok(Vec::new());
    }
    match res {
        Ok(queries) => {
            auth.cloud_search_history.set(queries.clone());
            Ok(queries)
        }
        Err(e) => Err(e.to_string()),
    }
}

pub async fn refresh_all_cloud_lists(
    yt: &YtClient,
    auth: AuthState,
    mut nav: crate::state::NavState,
) {
    let expected_gen = yt.auth_generation();
    let _ = futures_util::join!(
        refresh_cloud_playlists(yt, auth),
        refresh_cloud_subscriptions(yt, auth),
        refresh_cloud_search_history(yt, auth),
    );
    if yt.auth_generation() == expected_gen {
        nav.bump_subs();
        nav.bump_playlists();
    }
}
