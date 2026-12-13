use crate::state::AuthState;
use dioxus::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};
use yt_core::{RemotePlaylistsSnapshot, YtClient};

static REFRESH_SEQ: AtomicU64 = AtomicU64::new(0);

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
