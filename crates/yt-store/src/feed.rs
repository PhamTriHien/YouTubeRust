use crate::{Store, Subscription};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use yt_core::YtClient;
use yt_core::types::{Item, VideoItem};
use yt_services::ServicesClient;

pub const VIDEOS_TAB: &str = "EgZ2aWRlb3PyBgQKAjoA";
pub const SHORTS_TAB: &str = "EgZzaG9ydHPyBgUKA5oBAA==";
pub const LIVE_TAB: &str = "EgdzdHJlYW1z8gYECgJ6AA==";

pub fn cached_feed(store: &Store) -> (Vec<VideoItem>, Option<i64>) {
    let subs = store.subscriptions();
    let mut all = Vec::new();
    let mut oldest: Option<i64> = None;
    for s in subs {
        if let Some((vids, at)) = store.feed_cache_get(&s.channel_id) {
            oldest = Some(oldest.map_or(at, |o| o.min(at)));
            all.extend(vids);
        }
    }
    sort_feed(&mut all);
    (all, oldest)
}

pub fn sort_feed(v: &mut Vec<VideoItem>) {
    v.sort_by_key(|a| std::cmp::Reverse(a.published_ts.unwrap_or(0)));
    let mut seen = HashSet::new();
    v.retain(|x| seen.insert(x.id.clone()));
}

const RECENT_DATED_WINDOW_SECS: i64 = 7 * 86_400;

fn fallback_published_ts(v: &VideoItem, now: i64, order_idx: usize) -> i64 {
    if v.is_live {
        now
    } else {
        now - RECENT_DATED_WINDOW_SECS - 1 - (order_idx as i64)
    }
}

async fn fetch_channel(
    store: &Store,
    yt: &YtClient,
    services: &ServicesClient,
    sub: &Subscription,
    include_shorts: bool,
    include_live: bool,
) -> Option<Vec<VideoItem>> {
    let mut out: Vec<VideoItem> = Vec::new();
    let mut ok = false;
    let mut channel_name = sub.name.clone();
    let mut channel_avatar = sub.avatar.clone();

    if let Ok(page) = yt.channel(&sub.channel_id, Some(VIDEOS_TAB)).await {
        ok = true;
        if !page.info.name.is_empty() {
            channel_name = page.info.name.clone();
            if page.info.avatar.is_some() {
                channel_avatar = page.info.avatar.clone();
            }
            store.subscribe(&sub.channel_id, &page.info.name, page.info.avatar.as_deref());
        }
        out.extend(page.page.items.into_iter().filter_map(|item| match item {
            Item::Video(v) => Some(v),
            _ => None,
        }));
        for (tab, enabled) in [(SHORTS_TAB, include_shorts), (LIVE_TAB, include_live)] {
            if !enabled {
                continue;
            }
            if let Ok(tab_page) = yt.channel(&sub.channel_id, Some(tab)).await {
                let tab_valid = tab_page.tabs.is_empty()
                    || tab_page
                        .tabs
                        .iter()
                        .any(|t| t.selected && t.params.as_deref() == Some(tab));
                if !tab_valid {
                    continue;
                }
                let now = yt_core::json::now_unix();
                let mut undated_idx = 0usize;
                out.extend(tab_page.page.items.into_iter().filter_map(|item| match item {
                    Item::Video(mut v) => {
                        if v.channel_name.is_empty() {
                            v.channel_name = channel_name.clone();
                        }
                        v.channel_id.get_or_insert_with(|| sub.channel_id.clone());
                        if v.published_ts.is_none() {
                            v.published_ts = Some(fallback_published_ts(&v, now, undated_idx));
                            if !v.is_live {
                                undated_idx += 1;
                            }
                        }
                        Some(v)
                    }
                    _ => None,
                }));
            }
        }
    }

    if !ok && let Ok((rss_name, vids)) = services.channel_rss(&sub.channel_id).await {
        ok = true;
        if channel_name.is_empty() && !rss_name.is_empty() {
            channel_name = rss_name;
        }
        out = vids;
        if !include_shorts {
            out.retain(|v| !v.is_short);
        }
    }

    if !ok {
        return None;
    }

    let now = yt_core::json::now_unix();
    for v in &mut out {
        if v.channel_name.is_empty() {
            v.channel_name = channel_name.clone();
        }
        v.channel_id.get_or_insert_with(|| sub.channel_id.clone());
        if v.channel_avatar.is_none() {
            v.channel_avatar = channel_avatar.clone();
        }
        if v.is_live && v.published_ts.is_none() {
            v.published_ts = Some(fallback_published_ts(v, now, 0));
        }
    }
    Some(out)
}

pub async fn refresh_feed(
    store: &Arc<Store>,
    yt: &YtClient,
    services: &ServicesClient,
    include_shorts: bool,
    include_live: bool,
    progress: impl Fn(usize, usize) + Send + Sync + 'static,
) -> (Vec<VideoItem>, usize) {
    let subs = store.subscriptions();
    let total = subs.len();
    let sem = Arc::new(Semaphore::new(8));
    let done = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(AtomicUsize::new(0));
    let progress = Arc::new(progress);
    let mut set = JoinSet::new();

    for sub in subs {
        let store = Arc::clone(store);
        let yt = yt.clone();
        let services = services.clone();
        let sem = Arc::clone(&sem);
        let done = Arc::clone(&done);
        let failed = Arc::clone(&failed);
        let progress = Arc::clone(&progress);
        set.spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                failed.fetch_add(1, Ordering::Relaxed);
                let d = done.fetch_add(1, Ordering::SeqCst) + 1;
                progress(d, total);
                return;
            };
            match fetch_channel(&store, &yt, &services, &sub, include_shorts, include_live).await {
                Some(videos) => store.feed_cache_put(&sub.channel_id, &videos),
                None => {
                    tracing::debug!(channel_id = %sub.channel_id, "failed to refresh channel feed");
                    failed.fetch_add(1, Ordering::Relaxed);
                }
            }
            let d = done.fetch_add(1, Ordering::SeqCst) + 1;
            progress(d, total);
        });
    }

    while let Some(res) = set.join_next().await {
        if let Err(err) = res {
            tracing::warn!(error = %err, "feed refresh task failed");
            failed.fetch_add(1, Ordering::Relaxed);
        }
    }

    let (feed, _) = cached_feed(store);
    (feed, failed.load(Ordering::SeqCst))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::sample_video;

    #[test]
    fn fallback_published_ts_preserves_order_below_dated_recent_items() {
        let now = 1_700_000_000i64;
        let mut live = sample_video("live1", "Live Now", false);
        live.is_live = true;
        live.published_ts = None;

        let mut short1 = sample_video("short1", "First Short", true);
        short1.published_ts = None;

        let mut short2 = sample_video("short2", "Second Short", true);
        short2.published_ts = None;

        let mut recent_upload = sample_video("vid_new", "New Upload", false);
        recent_upload.published_ts = Some(now - 600);

        let mut day_old_upload = sample_video("vid_day", "Yesterday Upload", false);
        day_old_upload.published_ts = Some(now - 86_400);

        let mut very_old_upload = sample_video("vid_old", "Month Old Upload", false);
        very_old_upload.published_ts = Some(now - 30 * 86_400);

        live.published_ts = Some(fallback_published_ts(&live, now, 0));
        short1.published_ts = Some(fallback_published_ts(&short1, now, 0));
        short2.published_ts = Some(fallback_published_ts(&short2, now, 1));

        assert_eq!(live.published_ts, Some(now));
        assert_ne!(short1.published_ts, Some(now - 3600));
        assert!(short1.published_ts.unwrap() < day_old_upload.published_ts.unwrap());
        assert!(short1.published_ts.unwrap() > short2.published_ts.unwrap());

        let mut items = vec![
            very_old_upload,
            short2,
            day_old_upload,
            short1,
            recent_upload,
            live,
        ];
        sort_feed(&mut items);

        let ids: Vec<&str> = items.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["live1", "vid_new", "vid_day", "short1", "short2", "vid_old"]
        );
    }
}
