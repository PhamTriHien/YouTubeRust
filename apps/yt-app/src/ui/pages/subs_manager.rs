use crate::i18n::tr;
use crate::state::{AppContext, AuthState, NavState, Route};
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use yt_core::json::now_unix;
use yt_core::{ChannelAudit, ChannelHealth, ChannelItem, VideoItem};
use yt_store::{ChannelInteractionStats, CleanupMatch, evaluate_cleanup_reasons};

#[derive(Clone)]
struct EvaluatedChannel {
    sub: ChannelItem,
    stats: ChannelInteractionStats,
    audit: Option<ChannelAudit>,
    is_protected: bool,
    reasons: CleanupMatch,
    matches_rule: bool,
}

fn compute_cloud_interaction_stats(
    subs: &[ChannelItem],
    history_videos: &[VideoItem],
) -> HashMap<String, ChannelInteractionStats> {
    let mut by_id: HashSet<&str> = HashSet::with_capacity(subs.len());
    let mut by_name: HashMap<String, Vec<&str>> = HashMap::new();
    let mut stats: HashMap<String, ChannelInteractionStats> = HashMap::with_capacity(subs.len());

    for sub in subs {
        if sub.id.is_empty() {
            continue;
        }
        by_id.insert(sub.id.as_str());
        let name_key = sub.name.trim().to_lowercase();
        if !name_key.is_empty() {
            by_name.entry(name_key).or_default().push(sub.id.as_str());
        }
        stats.insert(
            sub.id.clone(),
            ChannelInteractionStats {
                channel_id: sub.id.clone(),
                watched_videos: 0,
                total_watch_secs: 0.0,
                last_watched_at: None,
                subscribed_at: 0,
            },
        );
    }

    for v in history_videos {
        let matched_id = v
            .channel_id
            .as_deref()
            .filter(|cid| !cid.is_empty() && by_id.contains(cid))
            .or_else(|| {
                let name_key = v.channel_name.trim().to_lowercase();
                if name_key.is_empty() {
                    return None;
                }
                by_name
                    .get(&name_key)
                    .and_then(|ids| (ids.len() == 1).then_some(ids[0]))
            });

        let Some(cid) = matched_id else {
            continue;
        };
        if let Some(entry) = stats.get_mut(cid) {
            entry.watched_videos += 1;
            let weight = f64::from(v.watched_percent.unwrap_or(100)) / 100.0;
            let dur = v.duration_secs.unwrap_or(0) as f64;
            entry.total_watch_secs += weight * dur;
        }
    }

    stats
}

fn channel_initial(name: &str) -> String {
    name.trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "C".to_string())
}

struct UnsubBatch {
    ctx: AppContext,
    auth: AuthState,
    yt: yt_core::YtClient,
    ids: Vec<String>,
    audits_snapshot: HashMap<String, ChannelAudit>,
    subs_snapshot: HashMap<String, ChannelItem>,
    nav: NavState,
    alive: Arc<AtomicBool>,
    removing: Signal<bool>,
    remove_progress: Signal<(usize, usize)>,
    remove_cancel_slot: Arc<Mutex<Arc<AtomicBool>>>,
    selected: Signal<HashSet<String>>,
    status_banner: Signal<Option<(bool, String)>>,
    recent_unsubscribed: Signal<Vec<ChannelItem>>,
    audits: Signal<HashMap<String, ChannelAudit>>,
    ui_lang: String,
}

fn execute_unsubscribe_batch(batch: UnsubBatch) {
    let UnsubBatch {
        ctx,
        mut auth,
        yt,
        ids,
        audits_snapshot,
        subs_snapshot,
        mut nav,
        alive,
        mut removing,
        mut remove_progress,
        remove_cancel_slot,
        mut selected,
        mut status_banner,
        mut recent_unsubscribed,
        mut audits,
        ui_lang,
    } = batch;
    if ids.is_empty() || *removing.peek() || !*auth.signed_in.peek() {
        return;
    }
    let auth_gen = yt.auth_generation();
    let cancel_flag = Arc::new(AtomicBool::new(false));
    if let Ok(mut guard) = remove_cancel_slot.lock() {
        *guard = Arc::clone(&cancel_flag);
    }
    removing.set(true);
    let total = ids.len();
    remove_progress.set((0, total));
    status_banner.set(None);

    spawn(async move {
        let mut ok_count = 0usize;
        let mut fail_count = 0usize;
        let mut last_err = String::new();
        let mut undone_candidates = Vec::new();
        let mut removed_ids = Vec::new();
        let mut auth_changed = false;

        for (idx, cid) in ids.into_iter().enumerate() {
            if yt.auth_generation() != auth_gen {
                auth_changed = true;
                break;
            }
            if cancel_flag.load(Ordering::Relaxed) {
                break;
            }
            let is_known_banned = audits_snapshot.get(&cid).is_some_and(|a| {
                matches!(a.health, ChannelHealth::BannedOrDeleted { .. })
            });

            let succeeded = match yt.set_subscribed(&cid, false).await {
                Ok(()) => true,
                Err(err) => {
                    if is_known_banned && yt_core::auth::is_channel_gone_error(&err) {
                        true
                    } else {
                        last_err = err.to_string();
                        false
                    }
                }
            };

            if yt.auth_generation() != auth_gen {
                auth_changed = true;
                break;
            }

            if succeeded {
                if let Some(sub) = subs_snapshot.get(&cid) {
                    auth.set_channel_subscribed(sub.clone(), false);
                    if !is_known_banned {
                        undone_candidates.push(sub.clone());
                    }
                } else {
                    auth.set_channel_subscribed(
                        ChannelItem {
                            id: cid.clone(),
                            ..Default::default()
                        },
                        false,
                    );
                }
                ok_count += 1;
                removed_ids.push(cid.clone());
            } else {
                fail_count += 1;
            }

            if alive.load(Ordering::SeqCst) {
                remove_progress.set((idx + 1, total));
            }
            if idx + 1 < total
                && !cancel_flag.load(Ordering::Relaxed)
                && yt.auth_generation() == auth_gen
            {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }

        if !removed_ids.is_empty() && !auth_changed {
            ctx.feed_snapshots.lock().remove("subscriptions");
            nav.bump_subs();
        }

        if !alive.load(Ordering::SeqCst) {
            return;
        }

        if auth_changed {
            removing.set(false);
            return;
        }

        if !removed_ids.is_empty() {
            let mut sel = selected.write();
            let mut aud = audits.write();
            for cid in &removed_ids {
                sel.remove(cid);
                aud.remove(cid);
            }
        }
        if !undone_candidates.is_empty() {
            let mut rec = recent_unsubscribed.write();
            for sub in undone_candidates {
                if !rec.iter().any(|x| x.id == sub.id) {
                    rec.insert(0, sub);
                }
            }
            rec.truncate(12);
        }

        removing.set(false);

        if fail_count > 0 {
            let msg = if ui_lang == "vi" {
                format!("Đã hủy {ok_count}/{total} kênh, lỗi {fail_count} kênh ({last_err})")
            } else {
                format!("Unsubscribed {ok_count}/{total}, {fail_count} failed ({last_err})")
            };
            status_banner.set(Some((true, msg)));
        } else if cancel_flag.load(Ordering::Relaxed) {
            let msg = if ui_lang == "vi" {
                format!("Đã dừng sau khi hủy {ok_count}/{total} kênh")
            } else {
                format!("Stopped after unsubscribing {ok_count}/{total} channels")
            };
            status_banner.set(Some((false, msg)));
        } else {
            let msg = if ui_lang == "vi" {
                format!("Đã hủy đăng ký {ok_count} kênh")
            } else {
                format!("Unsubscribed from {ok_count} channel(s)")
            };
            status_banner.set(Some((false, msg)));
        }
    });
}

#[component]
pub fn SubscriptionsManager() -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();

    let initial_acc_key = auth
        .active_account_id
        .peek()
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "default".to_string());
    let mut interaction_stats = use_signal(HashMap::<String, ChannelInteractionStats>::new);
    let mut history_total = use_signal(|| 0usize);
    let mut whitelist = use_signal(|| ctx.store.sub_manager_whitelist_load(&initial_acc_key));
    let mut loaded_wl_key = use_signal(|| initial_acc_key);
    let mut rules = use_signal(|| ctx.store.sub_cleanup_rules());
    let mut audits = use_signal(HashMap::<String, ChannelAudit>::new);

    let mut filter = use_signal(|| "all");
    let mut sort_mode = use_signal(|| "name".to_string());
    let mut search_query = use_signal(String::new);
    let mut selected = use_signal(HashSet::<String>::new);

    let alive = use_hook(|| Arc::new(AtomicBool::new(true)));
    let mut scanning = use_signal(|| false);
    let mut scan_progress = use_signal(|| (0usize, 0usize));
    let scan_cancel_slot = use_hook(|| Arc::new(Mutex::new(Arc::new(AtomicBool::new(false)))));

    let removing = use_signal(|| false);
    let remove_progress = use_signal(|| (0usize, 0usize));
    let remove_cancel_slot = use_hook(|| Arc::new(Mutex::new(Arc::new(AtomicBool::new(false)))));

    let mut confirm_batch = use_signal(|| None::<(String, Vec<String>)>);
    let mut status_banner = use_signal(|| None::<(bool, String)>);
    let mut recent_unsubscribed = use_signal(Vec::<ChannelItem>::new);

    {
        let alive_drop = Arc::clone(&alive);
        let scan_drop = Arc::clone(&scan_cancel_slot);
        let remove_drop = Arc::clone(&remove_cancel_slot);
        use_drop(move || {
            alive_drop.store(false, Ordering::SeqCst);
            if let Ok(flag) = scan_drop.lock() {
                flag.store(true, Ordering::SeqCst);
            }
            if let Ok(flag) = remove_drop.lock() {
                flag.store(true, Ordering::SeqCst);
            }
        });
    }

    {
        let store = ctx.store.clone();
        let scan_cancel_eff = Arc::clone(&scan_cancel_slot);
        let remove_cancel_eff = Arc::clone(&remove_cancel_slot);
        use_effect(move || {
            let _ver = *auth.version.read();
            let acc_key = auth
                .active_account_id
                .read()
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "default".to_string());
            if *loaded_wl_key.peek() != acc_key {
                loaded_wl_key.set(acc_key.clone());
                whitelist.set(store.sub_manager_whitelist_load(&acc_key));
                selected.write().clear();
                audits.write().clear();
                interaction_stats.write().clear();
                history_total.set(0);
                confirm_batch.set(None);
                recent_unsubscribed.write().clear();
                if let Ok(flag) = scan_cancel_eff.lock() {
                    flag.store(true, Ordering::SeqCst);
                }
                if let Ok(flag) = remove_cancel_eff.lock() {
                    flag.store(true, Ordering::SeqCst);
                }
            }
        });
    }

    let ui_lang = nav.settings.read().ui_language.clone();
    let signed_in = *auth.signed_in.read();
    if !signed_in {
        return rsx! {
            div { class: "status-box",
                p { {tr(&ui_lang, "Sign in to manage your YouTube subscriptions")} }
                button {
                    class: "btn btn-primary",
                    style: "margin-top: 10px;",
                    onclick: move |_| auth.open_add_account(),
                    {tr(&ui_lang, "Sign in")}
                }
            }
        };
    }

    let cur_rules = rules.read().clone();
    let wl = whitelist.read().clone();
    let aud_map = audits.read().clone();
    let stats_map = interaction_stats.read().clone();
    let hist_count = *history_total.read();
    let subs_list = auth.cloud_subscriptions.read().clone();
    let now = now_unix();

    let mut evaluated: Vec<EvaluatedChannel> = subs_list
        .iter()
        .map(|sub| {
            let stats = stats_map
                .get(&sub.id)
                .cloned()
                .unwrap_or(ChannelInteractionStats {
                    channel_id: sub.id.clone(),
                    watched_videos: 0,
                    total_watch_secs: 0.0,
                    last_watched_at: None,
                    subscribed_at: 0,
                });
            let audit = aud_map.get(&sub.id).cloned();
            let is_protected = wl.contains(&sub.id);
            let mut reasons = evaluate_cleanup_reasons(
                &cur_rules,
                &stats,
                audit.as_ref(),
                is_protected,
                now,
            );
            if hist_count == 0 {
                reasons.is_low_interaction = false;
            }
            let matches_rule = reasons.matches_any(&cur_rules, is_protected);
            EvaluatedChannel {
                sub: sub.clone(),
                stats,
                audit,
                is_protected,
                reasons,
                matches_rule,
            }
        })
        .collect();

    let count_all = evaluated.len();
    let count_banned = evaluated.iter().filter(|e| e.reasons.is_banned).count();
    let count_low = evaluated.iter().filter(|e| e.reasons.is_low_interaction).count();
    let count_inactive = evaluated.iter().filter(|e| e.reasons.is_inactive_uploads).count();
    let count_protected = evaluated.iter().filter(|e| e.is_protected).count();
    let count_matching = evaluated.iter().filter(|e| e.matches_rule).count();

    let cur_filter = filter();
    let q_lower = search_query.read().trim().to_lowercase();
    evaluated.retain(|e| {
        let cat_ok = match cur_filter {
            "banned" => e.reasons.is_banned,
            "low" => e.reasons.is_low_interaction,
            "inactive" => e.reasons.is_inactive_uploads,
            "protected" => e.is_protected,
            _ => true,
        };
        if !cat_ok {
            return false;
        }
        q_lower.is_empty()
            || e.sub.name.to_lowercase().contains(&q_lower)
            || e.sub.id.to_lowercase().contains(&q_lower)
    });

    match sort_mode.read().as_str() {
        "least_watched" => evaluated.sort_by(|a, b| {
            a.stats
                .watched_videos
                .cmp(&b.stats.watched_videos)
                .then_with(|| a.stats.last_watched_at.cmp(&b.stats.last_watched_at))
                .then_with(|| a.sub.name.to_lowercase().cmp(&b.sub.name.to_lowercase()))
        }),
        "most_watched" => evaluated.sort_by(|a, b| {
            b.stats
                .watched_videos
                .cmp(&a.stats.watched_videos)
                .then_with(|| b.stats.last_watched_at.cmp(&a.stats.last_watched_at))
                .then_with(|| a.sub.name.to_lowercase().cmp(&b.sub.name.to_lowercase()))
        }),
        "oldest_upload" => evaluated.sort_by(|a, b| {
            let ua = a.audit.as_ref().and_then(|x| x.latest_upload_ts).unwrap_or(i64::MAX);
            let ub = b.audit.as_ref().and_then(|x| x.latest_upload_ts).unwrap_or(i64::MAX);
            ua.cmp(&ub)
                .then_with(|| a.sub.name.to_lowercase().cmp(&b.sub.name.to_lowercase()))
        }),
        "banned_first" => evaluated.sort_by(|a, b| {
            b.reasons
                .is_banned
                .cmp(&a.reasons.is_banned)
                .then_with(|| b.reasons.is_low_interaction.cmp(&a.reasons.is_low_interaction))
                .then_with(|| a.sub.name.to_lowercase().cmp(&b.sub.name.to_lowercase()))
        }),
        _ => evaluated.sort_by_key(|a| a.sub.name.to_lowercase()),
    }

    let visible_ids: Vec<String> = evaluated.iter().map(|e| e.sub.id.clone()).collect();
    let matching_ids: Vec<String> = subs_list
        .iter()
        .filter_map(|sub| {
            let st = stats_map
                .get(&sub.id)
                .cloned()
                .unwrap_or(ChannelInteractionStats {
                    channel_id: sub.id.clone(),
                    subscribed_at: 0,
                    ..Default::default()
                });
            let aud = aud_map.get(&sub.id);
            let prot = wl.contains(&sub.id);
            let mut r = evaluate_cleanup_reasons(&cur_rules, &st, aud, prot, now);
            if hist_count == 0 {
                r.is_low_interaction = false;
            }
            r.matches_any(&cur_rules, prot).then(|| sub.id.clone())
        })
        .collect();

    let sel_set = selected.read().clone();
    let sel_count = sel_set.len();
    let is_scanning = scanning();
    let is_removing = removing();
    let (s_done, s_total) = scan_progress();
    let (r_done, r_total) = remove_progress();
    let subs_by_id: HashMap<String, ChannelItem> = subs_list
        .iter()
        .map(|s| (s.id.clone(), s.clone()))
        .collect();

    rsx! {
        div { class: "sub-mgr-panel",
            div { class: "sub-mgr-toolbar",
                div { class: "sub-mgr-search-wrap",
                    input {
                        class: "text-input",
                        style: "max-width: 300px;",
                        r#type: "text",
                        value: "{search_query}",
                        placeholder: "{tr(&ui_lang, \"Filter channels...\")}",
                        oninput: move |e| search_query.set(e.value()),
                    }
                    select {
                        class: "select-ctrl",
                        value: "{sort_mode}",
                        onchange: move |e| sort_mode.set(e.value()),
                        option { value: "name", {tr(&ui_lang, "Name A-Z")} }
                        option { value: "least_watched", {tr(&ui_lang, "Least watched")} }
                        option { value: "most_watched", {tr(&ui_lang, "Most watched")} }
                        option { value: "oldest_upload", {tr(&ui_lang, "Oldest upload")} }
                        option { value: "banned_first", {tr(&ui_lang, "Banned / Deleted first")} }
                    }
                }
                div { class: "row-gap",
                    if is_scanning {
                        span { class: "card-sub", {format!("{s_done}/{s_total}")} }
                        button {
                            class: "btn btn-danger",
                            onclick: {
                                let slot = Arc::clone(&scan_cancel_slot);
                                move |_| {
                                    if let Ok(flag) = slot.lock() {
                                        flag.store(true, Ordering::SeqCst);
                                    }
                                }
                            },
                            IconClose { size: 15 }
                            span { {tr(&ui_lang, "Stop")} }
                        }
                    } else {
                        button {
                            class: "btn btn-primary",
                            disabled: is_removing,
                            onclick: {
                                let yt = ctx.yt.clone();
                                let lang = ui_lang.clone();
                                let slot = Arc::clone(&scan_cancel_slot);
                                let alive_scan = Arc::clone(&alive);
                                move |_| {
                                    if *scanning.peek() || *removing.peek() {
                                        return;
                                    }
                                    let scan_auth_gen = yt.auth_generation();
                                    let cancel_flag = Arc::new(AtomicBool::new(false));
                                    if let Ok(mut guard) = slot.lock() {
                                        *guard = Arc::clone(&cancel_flag);
                                    }
                                    scanning.set(true);
                                    status_banner.set(None);
                                    confirm_batch.set(None);
                                    let yt = yt.clone();
                                    let lang = lang.clone();
                                    let alive_scan = Arc::clone(&alive_scan);
                                    spawn(async move {
                                        let mut refresh_err: Option<String> = None;
                                        let channels = match crate::playlist_sync::refresh_cloud_subscriptions(&yt, auth).await {
                                            Ok(list) => {
                                                if yt.auth_generation() == scan_auth_gen {
                                                    nav.bump_subs();
                                                }
                                                list
                                            }
                                            Err(e) => {
                                                if !alive_scan.load(Ordering::SeqCst)
                                                    || yt.auth_generation() != scan_auth_gen
                                                {
                                                    if alive_scan.load(Ordering::SeqCst) {
                                                        scanning.set(false);
                                                    }
                                                    return;
                                                }
                                                let fallback = auth.cloud_subscriptions.peek().clone();
                                                if fallback.is_empty() {
                                                    status_banner.set(Some((true, e)));
                                                    scanning.set(false);
                                                    return;
                                                }
                                                refresh_err = Some(e);
                                                fallback
                                            }
                                        };
                                        if !alive_scan.load(Ordering::SeqCst)
                                            || yt.auth_generation() != scan_auth_gen
                                        {
                                            if alive_scan.load(Ordering::SeqCst) {
                                                scanning.set(false);
                                            }
                                            return;
                                        }
                                        if !cancel_flag.load(Ordering::Relaxed)
                                            && let Ok(hist) = yt.remote_history_pages(5).await
                                        {
                                            if !alive_scan.load(Ordering::SeqCst)
                                                || yt.auth_generation() != scan_auth_gen
                                            {
                                                if alive_scan.load(Ordering::SeqCst) {
                                                    scanning.set(false);
                                                }
                                                return;
                                            }
                                            interaction_stats.set(compute_cloud_interaction_stats(&channels, &hist));
                                            history_total.set(hist.len());
                                        }

                                        let total = channels.len();
                                        scan_progress.set((0, total));
                                        if total == 0 || cancel_flag.load(Ordering::Relaxed) {
                                            scanning.set(false);
                                            if let Some(err) = refresh_err {
                                                status_banner.set(Some((true, err)));
                                            }
                                            return;
                                        }

                                        let sem = Arc::new(Semaphore::new(6));
                                        let mut set = JoinSet::new();
                                        for sub in channels {
                                            let yt = yt.clone();
                                            let sem = Arc::clone(&sem);
                                            let cancel = Arc::clone(&cancel_flag);
                                            let cid = sub.id;
                                            set.spawn(async move {
                                                if cancel.load(Ordering::Relaxed)
                                                    || yt.auth_generation() != scan_auth_gen
                                                {
                                                    return None;
                                                }
                                                let Ok(_permit) = sem.acquire_owned().await else {
                                                    return None;
                                                };
                                                if cancel.load(Ordering::Relaxed)
                                                    || yt.auth_generation() != scan_auth_gen
                                                {
                                                    return None;
                                                }
                                                Some(yt.audit_channel(&cid).await)
                                            });
                                        }

                                        let mut done = 0usize;
                                        let mut active_cnt = 0usize;
                                        let mut banned_cnt = 0usize;
                                        let mut err_cnt = 0usize;
                                        while let Some(res) = set.join_next().await {
                                            if !alive_scan.load(Ordering::SeqCst)
                                                || yt.auth_generation() != scan_auth_gen
                                            {
                                                set.abort_all();
                                                if alive_scan.load(Ordering::SeqCst) {
                                                    scanning.set(false);
                                                }
                                                return;
                                            }
                                            done += 1;
                                            scan_progress.set((done, total));
                                            if let Ok(Some(audit)) = res {
                                                match &audit.health {
                                                    ChannelHealth::Active => {
                                                        active_cnt += 1;
                                                        if let Some(name) = audit.name.as_deref()
                                                            && !name.is_empty()
                                                        {
                                                            let mut updated = auth
                                                                .cloud_subscriptions
                                                                .peek()
                                                                .iter()
                                                                .find(|c| c.id == audit.channel_id)
                                                                .cloned()
                                                                .unwrap_or_else(|| ChannelItem {
                                                                    id: audit.channel_id.clone(),
                                                                    ..Default::default()
                                                                });
                                                            updated.name = name.to_string();
                                                            if audit.avatar.is_some() {
                                                                updated.avatar = audit.avatar.clone();
                                                            }
                                                            auth.set_channel_subscribed(updated, true);
                                                        }
                                                    }
                                                    ChannelHealth::BannedOrDeleted { .. } => {
                                                        banned_cnt += 1;
                                                    }
                                                    ChannelHealth::CheckFailed { .. } => {
                                                        err_cnt += 1;
                                                    }
                                                }
                                                audits.write().insert(audit.channel_id.clone(), audit);
                                            }
                                            if cancel_flag.load(Ordering::Relaxed) {
                                                set.abort_all();
                                                break;
                                            }
                                        }
                                        if !alive_scan.load(Ordering::SeqCst)
                                            || yt.auth_generation() != scan_auth_gen
                                        {
                                            if alive_scan.load(Ordering::SeqCst) {
                                                scanning.set(false);
                                            }
                                            return;
                                        }
                                        nav.bump_subs();
                                        scanning.set(false);
                                        let msg = if lang == "vi" {
                                            format!(
                                                "Đã quét {done}/{total} kênh: {active_cnt} hoạt động, {banned_cnt} bị khóa/xóa, {err_cnt} lỗi"
                                            )
                                        } else {
                                            format!(
                                                "Scanned {done}/{total}: {active_cnt} active, {banned_cnt} banned/deleted, {err_cnt} failed"
                                            )
                                        };
                                        if let Some(err) = refresh_err {
                                            status_banner.set(Some((true, format!("{err} · {msg}"))));
                                        } else {
                                            status_banner.set(Some((false, msg)));
                                        }
                                    });
                                }
                            },
                            IconRefresh { size: 15 }
                            span { {tr(&ui_lang, "Scan channels")} }
                        }
                    }
                }
            }

            // Category filter chips
            div { class: "chips-row",
                button {
                    class: if cur_filter == "all" { "chip active" } else { "chip" },
                    onclick: move |_| filter.set("all"),
                    {format!("{} ({count_all})", tr(&ui_lang, "All"))}
                }
                button {
                    class: if cur_filter == "banned" { "chip active" } else { "chip" },
                    onclick: move |_| filter.set("banned"),
                    {format!("{} ({count_banned})", tr(&ui_lang, "Banned / Deleted"))}
                }
                button {
                    class: if cur_filter == "low" { "chip active" } else { "chip" },
                    onclick: move |_| filter.set("low"),
                    {format!("{} ({count_low})", tr(&ui_lang, "Low interaction"))}
                }
                button {
                    class: if cur_filter == "inactive" { "chip active" } else { "chip" },
                    onclick: move |_| filter.set("inactive"),
                    {format!("{} ({count_inactive})", tr(&ui_lang, "Inactive uploads"))}
                }
                button {
                    class: if cur_filter == "protected" { "chip active" } else { "chip" },
                    onclick: move |_| filter.set("protected"),
                    {format!("{} ({count_protected})", tr(&ui_lang, "Protected"))}
                }
            }

            // Auto-unsubscribe rule card
            div { class: "sub-mgr-rules",
                div { class: "sub-mgr-rules-head",
                    span { class: "sub-mgr-rules-title", {tr(&ui_lang, "Auto-unsubscribe rules")} }
                    div { class: "row-gap",
                        button {
                            class: "btn",
                            disabled: count_matching == 0 || is_removing,
                            onclick: {
                                let ids = matching_ids.clone();
                                move |_| {
                                    let mut sel = selected.write();
                                    for id in &ids {
                                        sel.insert(id.clone());
                                    }
                                }
                            },
                            {format!("{} ({count_matching})", tr(&ui_lang, "Select matching"))}
                        }
                        button {
                            class: "btn btn-danger",
                            disabled: count_matching == 0 || is_removing,
                            onclick: {
                                let ids = matching_ids.clone();
                                let lang = ui_lang.clone();
                                move |_| {
                                    let msg = if lang == "vi" {
                                        format!(
                                            "Tự hủy đăng ký {} kênh khớp quy tắc ({} bị khóa/xóa, {} ít tương tác, {} ngưng đăng; bỏ qua {} kênh được bảo vệ)?",
                                            ids.len(),
                                            count_banned,
                                            count_low,
                                            count_inactive,
                                            count_protected
                                        )
                                    } else {
                                        format!(
                                            "Auto-unsubscribe {} matching channels ({} banned/deleted, {} low interaction, {} inactive; skipping {} protected)?",
                                            ids.len(),
                                            count_banned,
                                            count_low,
                                            count_inactive,
                                            count_protected
                                        )
                                    };
                                    confirm_batch.set(Some((msg, ids.clone())));
                                }
                            },
                            IconTrash { size: 15 }
                            span { {format!("{} ({count_matching})", tr(&ui_lang, "Auto-unsubscribe"))} }
                        }
                    }
                }
                div { class: "sub-mgr-rules-grid",
                    label { class: "sub-mgr-rule-item",
                        input {
                            r#type: "checkbox",
                            checked: cur_rules.remove_banned,
                            onchange: {
                                let store = ctx.store.clone();
                                move |e| {
                                    let mut next = rules.peek().clone();
                                    next.remove_banned = e.checked();
                                    store.save_sub_cleanup_rules(&next);
                                    rules.set(next);
                                }
                            },
                        }
                        span { {tr(&ui_lang, "Banned / Deleted")} }
                    }
                    div { class: "sub-mgr-rule-item",
                        label { class: "row-gap",
                            input {
                                r#type: "checkbox",
                                checked: cur_rules.remove_low_interaction,
                                onchange: {
                                    let store = ctx.store.clone();
                                    move |e| {
                                        let mut next = rules.peek().clone();
                                        next.remove_low_interaction = e.checked();
                                        store.save_sub_cleanup_rules(&next);
                                        rules.set(next);
                                    }
                                },
                            }
                            span { {tr(&ui_lang, "Low interaction")} }
                        }
                        select {
                            class: "select-ctrl",
                            value: "{cur_rules.min_watched_videos.max(1)}",
                            onchange: {
                                let store = ctx.store.clone();
                                move |e| {
                                    if let Ok(min_vids) = e.value().parse::<usize>() {
                                        let mut next = rules.peek().clone();
                                        next.min_watched_videos = min_vids.max(1);
                                        store.save_sub_cleanup_rules(&next);
                                        rules.set(next);
                                    }
                                }
                            },
                            option {
                                value: "1",
                                selected: cur_rules.min_watched_videos <= 1,
                                {if ui_lang == "vi" { "< 1 video đã xem" } else { "< 1 watched video" }}
                            }
                            option {
                                value: "2",
                                selected: cur_rules.min_watched_videos == 2,
                                {if ui_lang == "vi" { "< 2 video đã xem" } else { "< 2 watched videos" }}
                            }
                            option {
                                value: "3",
                                selected: cur_rules.min_watched_videos == 3,
                                {if ui_lang == "vi" { "< 3 video đã xem" } else { "< 3 watched videos" }}
                            }
                            option {
                                value: "5",
                                selected: cur_rules.min_watched_videos >= 5,
                                {if ui_lang == "vi" { "< 5 video đã xem" } else { "< 5 watched videos" }}
                            }
                        }
                    }
                    div { class: "sub-mgr-rule-item",
                        label { class: "row-gap",
                            input {
                                r#type: "checkbox",
                                checked: cur_rules.remove_inactive_uploads,
                                onchange: {
                                    let store = ctx.store.clone();
                                    move |e| {
                                        let mut next = rules.peek().clone();
                                        next.remove_inactive_uploads = e.checked();
                                        store.save_sub_cleanup_rules(&next);
                                        rules.set(next);
                                    }
                                },
                            }
                            span { {tr(&ui_lang, "Inactive uploads")} }
                        }
                        select {
                            class: "select-ctrl",
                            value: "{cur_rules.inactive_upload_days}",
                            onchange: {
                                let store = ctx.store.clone();
                                move |e| {
                                    if let Ok(days) = e.value().parse::<u32>() {
                                        let mut next = rules.peek().clone();
                                        next.inactive_upload_days = days;
                                        store.save_sub_cleanup_rules(&next);
                                        rules.set(next);
                                    }
                                }
                            },
                            option { value: "180", {tr(&ui_lang, "180 days")} }
                            option { value: "365", {tr(&ui_lang, "365 days")} }
                            option { value: "730", {tr(&ui_lang, "730 days")} }
                        }
                    }
                }
                if hist_count == 0 {
                    div { class: "sub-mgr-warn",
                        {tr(&ui_lang, "No watch history loaded yet. Scan channels to load YouTube watch history first.")}
                    }
                }
            }

            // Bulk selection toolbar
            if sel_count > 0 || is_removing {
                div { class: "sub-mgr-bulk",
                    if is_removing {
                        span { class: "card-sub", {format!("{} {r_done}/{r_total}", tr(&ui_lang, "Unsubscribing..."))} }
                        button {
                            class: "btn btn-danger",
                            onclick: {
                                let slot = Arc::clone(&remove_cancel_slot);
                                move |_| {
                                    if let Ok(flag) = slot.lock() {
                                        flag.store(true, Ordering::SeqCst);
                                    }
                                }
                            },
                            IconClose { size: 15 }
                            span { {tr(&ui_lang, "Stop")} }
                        }
                    } else {
                        span { class: "card-sub",
                            {if ui_lang == "vi" { format!("Đã chọn {sel_count} kênh") } else { format!("{sel_count} selected") }}
                        }
                        div { class: "row-gap",
                            button {
                                class: "btn",
                                onclick: {
                                    let ids = visible_ids.clone();
                                    move |_| {
                                        let mut s = selected.write();
                                        for id in &ids {
                                            s.insert(id.clone());
                                        }
                                    }
                                },
                                {tr(&ui_lang, "Select all")}
                            }
                            button {
                                class: "btn",
                                onclick: move |_| selected.write().clear(),
                                {tr(&ui_lang, "Deselect")}
                            }
                            button {
                                class: "btn btn-danger",
                                onclick: {
                                    let ids: Vec<String> = sel_set.iter().cloned().collect();
                                    let lang = ui_lang.clone();
                                    move |_| {
                                        let msg = if lang == "vi" {
                                            format!("Hủy đăng ký {} kênh đã chọn?", ids.len())
                                        } else {
                                            format!("Unsubscribe from {} selected channels?", ids.len())
                                        };
                                        confirm_batch.set(Some((msg, ids.clone())));
                                    }
                                },
                                IconTrash { size: 15 }
                                span { {format!("{} ({sel_count})", tr(&ui_lang, "Unsubscribe selected"))} }
                            }
                        }
                    }
                }
            }

            // Inline 2-step confirmation bar
            if let Some((confirm_msg, pending_ids)) = confirm_batch() {
                div { class: "sub-mgr-confirm",
                    span { "{confirm_msg}" }
                    div { class: "row-gap",
                        button {
                            class: "btn",
                            onclick: move |_| confirm_batch.set(None),
                            {tr(&ui_lang, "Cancel")}
                        }
                        button {
                            class: "btn btn-danger",
                            disabled: is_removing,
                            onclick: {
                                let ctx_batch = ctx.clone();
                                let yt = ctx.yt.clone();
                                let aud_snap = aud_map.clone();
                                let subs_snap = subs_by_id.clone();
                                let lang = ui_lang.clone();
                                let alive_batch = Arc::clone(&alive);
                                let remove_slot = Arc::clone(&remove_cancel_slot);
                                move |_| {
                                    confirm_batch.set(None);
                                    execute_unsubscribe_batch(UnsubBatch {
                                        ctx: ctx_batch.clone(),
                                        auth,
                                        yt: yt.clone(),
                                        ids: pending_ids.clone(),
                                        audits_snapshot: aud_snap.clone(),
                                        subs_snapshot: subs_snap.clone(),
                                        nav,
                                        alive: Arc::clone(&alive_batch),
                                        removing,
                                        remove_progress,
                                        remove_cancel_slot: Arc::clone(&remove_slot),
                                        selected,
                                        status_banner,
                                        recent_unsubscribed,
                                        audits,
                                        ui_lang: lang.clone(),
                                    });
                                }
                            },
                            IconTrash { size: 15 }
                            span { {tr(&ui_lang, "Confirm unsubscribe")} }
                        }
                    }
                }
            }

            if let Some((is_err, msg)) = status_banner() {
                div {
                    class: if is_err { "status-box status-err" } else { "status-box" },
                    style: "margin-bottom: 12px; padding: 10px 14px; text-align: left;",
                    "{msg}"
                }
            }

            // Recent unsubscribes undo bar
            if !recent_unsubscribed.read().is_empty() {
                div { class: "sub-mgr-undo-bar",
                    for undone in recent_unsubscribed.read().iter().take(4).cloned() {
                        {
                            let uid = undone.id.clone();
                            let uname = undone.name.clone();
                            let yt = ctx.yt.clone();
                            let alive_u = Arc::clone(&alive);
                            rsx! {
                                div { key: "undo-{uid}", class: "sub-mgr-undo-chip",
                                    span { "{uname}" }
                                    button {
                                        class: "btn",
                                        style: "padding: 4px 10px; font-size: 12px;",
                                        onclick: move |_| {
                                            let uid = uid.clone();
                                            let undone = undone.clone();
                                            let yt = yt.clone();
                                            let auth_gen = yt.auth_generation();
                                            let alive_u = Arc::clone(&alive_u);
                                            spawn(async move {
                                                let res = yt.set_subscribed(&uid, true).await;
                                                if !alive_u.load(Ordering::Acquire)
                                                    || yt.auth_generation() != auth_gen
                                                {
                                                    return;
                                                }
                                                match res {
                                                    Ok(()) => {
                                                        auth.set_channel_subscribed(undone, true);
                                                        recent_unsubscribed.write().retain(|x| x.id != uid);
                                                        nav.bump_subs();
                                                    }
                                                    Err(e) => {
                                                        status_banner.set(Some((true, e.to_string())));
                                                    }
                                                }
                                            });
                                        },
                                        {tr(&ui_lang, "Undo")}
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if evaluated.is_empty() {
                div { class: "status-box",
                    if count_all == 0 {
                        {tr(&ui_lang, "No subscribed channels yet.")}
                    } else {
                        {tr(&ui_lang, "No matching results.")}
                    }
                }
            } else {
                div { class: "sub-mgr-list",
                    for entry in evaluated.into_iter() {
                        {
                            let cid = entry.sub.id.clone();
                            let cname = entry.sub.name.clone();
                            let cav = entry.sub.avatar.clone();
                            let is_checked = sel_set.contains(&cid);
                            let is_protected = entry.is_protected;
                            let is_banned = entry.reasons.is_banned;
                            let init = channel_initial(&cname);
                            let upload_str = match &entry.audit {
                                Some(a) => match &a.health {
                                    ChannelHealth::BannedOrDeleted { reason } => reason.clone(),
                                    ChannelHealth::CheckFailed { reason } => reason.clone(),
                                    ChannelHealth::Active => a
                                        .latest_upload_text
                                        .clone()
                                        .unwrap_or_else(|| tr(&ui_lang, "No uploads").to_string()),
                                },
                                None => tr(&ui_lang, "Not scanned").to_string(),
                            };
                            let stats_line = format!(
                                "{} {} · {}: {}",
                                entry.stats.watched_videos,
                                tr(&ui_lang, "watched"),
                                tr(&ui_lang, "Latest upload"),
                                upload_str,
                            );

                            let cid_chk = cid.clone();
                            let cid_nav = cid.clone();
                            let cid_prot = cid.clone();
                            let cid_del = cid.clone();
                            let cname_del = cname.clone();
                            rsx! {
                                div {
                                    key: "mgr-{cid}",
                                    class: if is_checked { "sub-mgr-row selected" } else { "sub-mgr-row" },
                                    div { class: "sub-mgr-row-left",
                                        input {
                                            r#type: "checkbox",
                                            checked: is_checked,
                                            onchange: move |e| {
                                                let mut s = selected.write();
                                                if e.checked() {
                                                    s.insert(cid_chk.clone());
                                                } else {
                                                    s.remove(&cid_chk);
                                                }
                                            },
                                        }
                                        if let Some(av) = cav.as_deref().filter(|s| !s.trim().is_empty()) {
                                            img { class: "avatar-sm", src: "{av}", loading: "lazy" }
                                        } else {
                                            span {
                                                class: "avatar-sm",
                                                style: "display: inline-flex; align-items: center; justify-content: center; font-weight: 700;",
                                                "{init}"
                                            }
                                        }
                                        div { class: "sub-mgr-meta",
                                            div { class: "row-gap",
                                                button {
                                                    class: "sub-mgr-name",
                                                    disabled: is_banned,
                                                    onclick: move |_| {
                                                        if !is_banned {
                                                            nav.navigate(Route::Channel {
                                                                channel_id: cid_nav.clone(),
                                                            });
                                                        }
                                                    },
                                                    "{cname}"
                                                }
                                                if is_protected {
                                                    span { class: "sub-mgr-pill info", {tr(&ui_lang, "Protected")} }
                                                }
                                                if is_banned {
                                                    span { class: "sub-mgr-pill danger", {tr(&ui_lang, "Banned / Deleted")} }
                                                } else if matches!(entry.audit.as_ref().map(|a| &a.health), Some(ChannelHealth::CheckFailed { .. })) {
                                                    span { class: "sub-mgr-pill muted", {tr(&ui_lang, "Check failed")} }
                                                } else if matches!(entry.audit.as_ref().map(|a| &a.health), Some(ChannelHealth::Active)) {
                                                    span { class: "sub-mgr-pill ok", {tr(&ui_lang, "Active")} }
                                                }
                                                if entry.reasons.is_low_interaction {
                                                    span { class: "sub-mgr-pill warn", {tr(&ui_lang, "Low interaction")} }
                                                }
                                                if entry.reasons.is_inactive_uploads {
                                                    span { class: "sub-mgr-pill warn", {tr(&ui_lang, "Inactive uploads")} }
                                                }
                                            }
                                            div { class: "card-sub", "{stats_line}" }
                                        }
                                    }
                                    div { class: "sub-mgr-row-actions",
                                        button {
                                            class: if is_protected { "btn btn-active" } else { "btn" },
                                            title: if is_protected { tr(&ui_lang, "Unprotect") } else { tr(&ui_lang, "Protect") },
                                            onclick: {
                                                let store = ctx.store.clone();
                                                move |_| {
                                                    let next_prot = !is_protected;
                                                    let snapshot = {
                                                        let mut wl_w = whitelist.write();
                                                        if next_prot {
                                                            wl_w.insert(cid_prot.clone());
                                                        } else {
                                                            wl_w.remove(&cid_prot);
                                                        }
                                                        wl_w.clone()
                                                    };
                                                    let acc_key = auth
                                                        .active_account_id
                                                        .peek()
                                                        .clone()
                                                        .filter(|s| !s.trim().is_empty())
                                                        .unwrap_or_else(|| "default".to_string());
                                                    store.sub_manager_whitelist_save(&acc_key, &snapshot);
                                                    if next_prot {
                                                        selected.write().remove(&cid_prot);
                                                    }
                                                }
                                            },
                                            IconShield { size: 15 }
                                            span { {if is_protected { tr(&ui_lang, "Unprotect") } else { tr(&ui_lang, "Protect") }} }
                                        }
                                        button {
                                            class: "btn btn-danger",
                                            disabled: is_removing,
                                            title: "{tr(&ui_lang, \"Unsubscribe\")}",
                                            onclick: {
                                                let lang = ui_lang.clone();
                                                move |_| {
                                                    let msg = if lang == "vi" {
                                                        format!("Hủy đăng ký kênh {cname_del}?")
                                                    } else {
                                                        format!("Unsubscribe from {cname_del}?")
                                                    };
                                                    confirm_batch.set(Some((msg, vec![cid_del.clone()])));
                                                }
                                            },
                                            IconTrash { size: 15 }
                                            span { {tr(&ui_lang, "Unsubscribe")} }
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
