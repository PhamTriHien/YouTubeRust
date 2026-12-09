use futures_util::future::join_all;
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex;
use yt_core::json::is_valid_video_id;
use yt_core::{PlaylistPrivacy, RemotePlaylistsSnapshot, VideoItem, YtClient};
use yt_store::Store;

#[derive(Clone, Debug, Default)]
pub struct PlaylistSyncReport {
    pub pulled_playlists: usize,
    pub pushed_playlists: usize,
    pub synced_tracks: usize,
    pub saved_playlists: usize,
    pub snapshot: RemotePlaylistsSnapshot,
    pub errors: Vec<String>,
}

fn sync_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn merge_remote_and_local_videos(
    mut remote: Vec<VideoItem>,
    local_only: Vec<VideoItem>,
) -> Vec<VideoItem> {
    remote.extend(local_only);
    remote
}

fn collect_local_only_valid_videos(
    local_items: &[VideoItem],
    remote_videos: &[VideoItem],
) -> Vec<VideoItem> {
    let remote_ids: HashSet<&str> = remote_videos.iter().map(|v| v.id.as_str()).collect();
    let mut seen_local = HashSet::new();
    local_items
        .iter()
        .filter(|v| {
            is_valid_video_id(&v.id)
                && !remote_ids.contains(v.id.as_str())
                && seen_local.insert(v.id.as_str())
        })
        .cloned()
        .collect()
}

pub async fn sync_playlists_with_cloud(
    yt: &YtClient,
    store: &Arc<Store>,
    push_local_unlinked: bool,
) -> Result<PlaylistSyncReport, String> {
    let _guard = sync_lock().lock().await;
    let snapshot = yt
        .remote_playlists_detailed()
        .await
        .map_err(|e| e.to_string())?;

    let mut report = PlaylistSyncReport {
        saved_playlists: store.merge_remote_saved_playlists(&snapshot.saved),
        snapshot: snapshot.clone(),
        ..Default::default()
    };

    let has_web = yt.has_web_auth();

    for chunk in snapshot.owned.chunks(4) {
        let futs = chunk.iter().map(|rpl| {
            let yt = yt.clone();
            let rid = rpl.id.clone();
            let fallback_title = rpl.title.clone();
            async move {
                let res = yt.playlist_all_videos(&rid, 10).await;
                (rid, fallback_title, res)
            }
        });
        let results = join_all(futs).await;

        for (rid, fallback_title, res) in results {
            match res {
                Ok((page, remote_videos)) => {
                    let effective_title = if !page.info.title.trim().is_empty() {
                        page.info.title.trim()
                    } else {
                        fallback_title.trim()
                    };
                    let (lid, created) = store.playlist_upsert_remote(&rid, effective_title);
                    if lid <= 0 {
                        continue;
                    }
                    if created {
                        report.pulled_playlists += 1;
                    }
                    let local_items = store.playlist_items(lid);
                    let missing_on_remote = collect_local_only_valid_videos(&local_items, &remote_videos);
                    let mut pushed = 0usize;
                    if !missing_on_remote.is_empty() && has_web {
                        let id_refs: Vec<&str> =
                            missing_on_remote.iter().map(|v| v.id.as_str()).collect();
                        match yt.playlist_add_videos(&rid, &id_refs).await {
                            Ok(()) => {
                                pushed = id_refs.len();
                                report.synced_tracks += pushed;
                            }
                            Err(e) => {
                                report.errors.push(format!("{effective_title}: {e}"));
                            }
                        }
                    }
                    let merged = merge_remote_and_local_videos(remote_videos, missing_on_remote);
                    let pulled = store.playlist_sync_items(lid, &merged);
                    if pushed == 0 || pulled > 0 {
                        report.synced_tracks += pulled;
                    }
                }
                Err(e) => {
                    let (lid, created) = store.playlist_upsert_remote(&rid, &fallback_title);
                    if lid > 0 && created {
                        report.pulled_playlists += 1;
                    }
                    report.errors.push(format!("{fallback_title}: {e}"));
                }
            }
        }
    }

    if push_local_unlinked && has_web {
        for pl in store.playlists() {
            if pl.protected || pl.yt_id.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                continue;
            }
            let title = pl.name.trim().to_string();
            if title.is_empty() {
                continue;
            }
            match yt.playlist_create(&title, PlaylistPrivacy::Private, &[]).await {
                Ok(yt_id) => {
                    store.playlist_set_yt_id(pl.id, Some(&yt_id));
                    report.pushed_playlists += 1;
                    let local_items = store.playlist_items(pl.id);
                    let id_refs: Vec<&str> = local_items
                        .iter()
                        .map(|v| v.id.as_str())
                        .filter(|id| is_valid_video_id(id))
                        .collect();
                    if !id_refs.is_empty() {
                        match yt.playlist_add_videos(&yt_id, &id_refs).await {
                            Ok(()) => report.synced_tracks += id_refs.len(),
                            Err(e) => report.errors.push(format!("{title}: {e}")),
                        }
                    }
                }
                Err(e) => {
                    report.errors.push(format!("{title}: {e}"));
                }
            }
        }
    }

    Ok(report)
}

pub async fn sync_single_local_playlist(
    yt: &YtClient,
    store: &Arc<Store>,
    local_id: i64,
    privacy: PlaylistPrivacy,
) -> Result<(String, usize), String> {
    let _guard = sync_lock().lock().await;
    let pl = store
        .playlists()
        .into_iter()
        .find(|p| p.id == local_id)
        .ok_or_else(|| "Playlist not found".to_string())?;
    if pl.protected {
        return Err("Built-in playlist uses separate remote endpoint".to_string());
    }

    let has_web = yt.has_web_auth();
    if let Some(rid) = pl.yt_id.clone().filter(|s| !s.trim().is_empty()) {
        let (page, remote_videos) = yt
            .playlist_all_videos(&rid, 15)
            .await
            .map_err(|e| e.to_string())?;
        if !page.info.title.trim().is_empty() {
            store.playlist_upsert_remote(&rid, &page.info.title);
        }
        let local_items = store.playlist_items(local_id);
        let missing_on_remote = collect_local_only_valid_videos(&local_items, &remote_videos);
        let mut pushed = 0usize;
        if !missing_on_remote.is_empty() && has_web {
            let id_refs: Vec<&str> = missing_on_remote.iter().map(|v| v.id.as_str()).collect();
            yt.playlist_add_videos(&rid, &id_refs)
                .await
                .map_err(|e| e.to_string())?;
            pushed = id_refs.len();
        }
        let merged = merge_remote_and_local_videos(remote_videos, missing_on_remote);
        let pulled = store.playlist_sync_items(local_id, &merged);
        return Ok((rid, pulled + pushed));
    }

    if !has_web {
        return Err("Connect Browser or Cookies sign-in to sync playlists to YouTube.".to_string());
    }
    let yt_id = yt
        .playlist_create(pl.name.trim(), privacy, &[])
        .await
        .map_err(|e| e.to_string())?;
    store.playlist_set_yt_id(local_id, Some(&yt_id));

    let local_items = store.playlist_items(local_id);
    let id_refs: Vec<&str> = local_items
        .iter()
        .map(|v| v.id.as_str())
        .filter(|id| is_valid_video_id(id))
        .collect();
    if !id_refs.is_empty() {
        yt.playlist_add_videos(&yt_id, &id_refs)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok((yt_id, id_refs.len()))
}

pub async fn create_playlist_synced(
    yt: &YtClient,
    store: &Arc<Store>,
    name: &str,
    privacy: PlaylistPrivacy,
    initial_videos: &[VideoItem],
    sync_cloud: bool,
) -> (i64, Option<String>, Option<String>) {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return (0, None, Some("Playlist name cannot be empty".into()));
    }
    let lid = store.playlist_create(trimmed);
    if lid <= 0 {
        return (0, None, Some("Failed to save playlist".into()));
    }
    for v in initial_videos {
        store.playlist_add(lid, v);
    }
    if !sync_cloud || !yt.has_web_auth() {
        return (lid, None, None);
    }

    let _guard = sync_lock().lock().await;
    match yt.playlist_create(trimmed, privacy, &[]).await {
        Ok(yt_id) => {
            store.playlist_set_yt_id(lid, Some(&yt_id));
            let id_refs: Vec<&str> = initial_videos
                .iter()
                .map(|v| v.id.as_str())
                .filter(|id| is_valid_video_id(id))
                .collect();
            if !id_refs.is_empty()
                && let Err(e) = yt.playlist_add_videos(&yt_id, &id_refs).await
            {
                return (lid, Some(yt_id), Some(e.to_string()));
            }
            (lid, Some(yt_id), None)
        }
        Err(e) => (lid, None, Some(e.to_string())),
    }
}
