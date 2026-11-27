use crate::Store;
use rand::seq::IndexedRandom;
use std::collections::HashSet;
use std::time::{Duration, Instant};
use tokio::task::JoinSet;
use yt_core::YtClient;
use yt_core::types::{Item, SearchFilter, VideoItem};

const RECENT_SEEDS: usize = 6;
const OLDER_SEEDS: usize = 2;
const SEARCHES: usize = 3;
const KEEP: Duration = Duration::from_secs(20 * 60);

pub fn available(store: &Store) -> bool {
    store.settings_snapshot().history_enabled && !store.history_list("", 1).is_empty()
}

fn history_mark(store: &Store) -> u64 {
    store
        .history_list("", 3)
        .iter()
        .map(|h| h.watched_at as u64)
        .sum()
}

pub async fn for_you(store: &Store, yt: &YtClient) -> Vec<Item> {
    let mark = history_mark(store);
    {
        let cache = store.recommend_cache.lock();
        if let Some((items, at, m)) = cache.as_ref()
            && at.elapsed() < KEEP
            && *m == mark
        {
            return items.clone();
        }
    }

    let history = store.history_list("", 400);
    if history.is_empty() {
        return Vec::new();
    }

    let watched: HashSet<String> = history.iter().map(|h| h.video.id.clone()).collect();
    let mut channels = HashSet::new();
    let longs: Vec<&VideoItem> = history
        .iter()
        .map(|h| &h.video)
        .filter(|v| !v.is_short)
        .filter(|v| {
            channels.insert(
                v.channel_id
                    .clone()
                    .unwrap_or_else(|| v.channel_name.clone()),
            )
        })
        .collect();

    let mut seeds: Vec<String> = longs
        .iter()
        .take(RECENT_SEEDS)
        .map(|v| v.id.clone())
        .collect();
    let older: Vec<&&VideoItem> = longs.iter().skip(RECENT_SEEDS).collect();
    seeds.extend(
        older
            .choose_multiple(&mut rand::rng(), OLDER_SEEDS)
            .map(|v| v.id.clone()),
    );

    let queries = store.search_history("", SEARCHES);
    let total_tasks = seeds.len() + queries.len();
    let offset = seeds.len();
    let mut set = JoinSet::new();

    for (idx, id) in seeds.into_iter().enumerate() {
        let yt = yt.clone();
        set.spawn(async move {
            let vids = yt
                .watch_next(&id, None)
                .await
                .map(|w| videos(w.related))
                .unwrap_or_default();
            (idx, vids)
        });
    }

    for (qi, q) in queries.into_iter().enumerate() {
        let yt = yt.clone();
        let idx = offset + qi;
        set.spawn(async move {
            let vids = yt
                .search(&q, &SearchFilter::default())
                .await
                .map(|p| videos(p.items).into_iter().take(8).collect())
                .unwrap_or_default();
            (idx, vids)
        });
    }

    let mut lists = vec![Vec::new(); total_tasks];
    while let Some(res) = set.join_next().await {
        match res {
            Ok((idx, vids)) => lists[idx] = vids,
            Err(err) => tracing::warn!(error = %err, "recommendation task failed"),
        }
    }

    let mut out = Vec::new();
    let mut seen = watched;
    let mut iters: Vec<_> = lists.into_iter().map(Vec::into_iter).collect();
    loop {
        let mut any = false;
        for it in &mut iters {
            for _ in 0..2 {
                if let Some(v) = it.next() {
                    any = true;
                    if seen.insert(v.id.clone()) {
                        out.push(Item::Video(v));
                    }
                }
            }
        }
        if !any {
            break;
        }
    }

    if !out.is_empty() {
        *store.recommend_cache.lock() = Some((out.clone(), Instant::now(), mark));
    }
    out
}

fn videos(items: Vec<Item>) -> Vec<VideoItem> {
    items
        .into_iter()
        .filter_map(|i| match i {
            Item::Video(v) if !v.is_short && !v.is_upcoming => Some(v),
            _ => None,
        })
        .collect()
}
