use crate::i18n::tr;
use crate::state::{AppContext, AuthState, NavState, Route};
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use yt_core::json::{now_unix, relative_from_ts};
use yt_core::{ChannelAudit, ChannelHealth};
use yt_store::{
    ChannelInteractionStats, CleanupMatch, Subscription, evaluate_cleanup_reasons,
};

#[derive(Clone)]
struct EvaluatedChannel {
    sub: Subscription,
    added_at: i64,
    stats: ChannelInteractionStats,
    audit: Option<ChannelAudit>,
    is_protected: bool,
    reasons: CleanupMatch,
    matches_rule: bool,
}

fn channel_initial(name: &str) -> String {
    name.trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "C".to_string())
}

struct UnsubBatch {
    store: Arc<yt_store::Store>,
    yt: yt_core::YtClient,
    signed_in: bool,
    ids: Vec<String>,
    audits_snapshot: HashMap<String, ChannelAudit>,
    subs_snapshot: HashMap<String, Subscription>,
    nav: NavState,
    removing: Signal<bool>,
    remove_progress: Signal<(usize, usize)>,
    remove_cancel: Signal<Arc<AtomicBool>>,
    selected: Signal<HashSet<String>>,
    status_banner: Signal<Option<(bool, String)>>,
    recent_unsubscribed: Signal<Vec<Subscription>>,
    audits: Signal<HashMap<String, ChannelAudit>>,
    ui_lang: String,
}

fn execute_unsubscribe_batch(batch: UnsubBatch) {
    let UnsubBatch {
        store,
        yt,
        signed_in,
        ids,
        audits_snapshot,
        subs_snapshot,
        mut nav,
        mut removing,
        mut remove_progress,
        mut remove_cancel,
        mut selected,
        mut status_banner,
        mut recent_unsubscribed,
        mut audits,
        ui_lang,
    } = batch;
    if ids.is_empty() || *removing.peek() {
        return;
    }
    let cancel_flag = Arc::new(AtomicBool::new(false));
    remove_cancel.set(Arc::clone(&cancel_flag));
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

        for (idx, cid) in ids.into_iter().enumerate() {
            if cancel_flag.load(Ordering::Relaxed) {
                break;
            }
            let is_known_banned = audits_snapshot.get(&cid).is_some_and(|a| {
                matches!(a.health, ChannelHealth::BannedOrDeleted { .. })
            });

            let succeeded = if signed_in {
                match yt.set_subscribed(&cid, false).await {
                    Ok(()) => true,
                    Err(err) => {
                        if is_known_banned && yt_core::auth::is_channel_gone_error(&err) {
                            true
                        } else {
                            last_err = err.to_string();
                            false
                        }
                    }
                }
            } else {
                true
            };

            if succeeded {
                store.unsubscribe(&cid);
                ok_count += 1;
                removed_ids.push(cid.clone());
                if !is_known_banned
                    && let Some(sub) = subs_snapshot.get(&cid)
                {
                    undone_candidates.push(sub.clone());
                }
            } else {
                fail_count += 1;
            }

            remove_progress.set((idx + 1, total));
            if idx + 1 < total && !cancel_flag.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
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
                if !rec.iter().any(|x| x.channel_id == sub.channel_id) {
                    rec.insert(0, sub);
                }
            }
            rec.truncate(12);
        }

        nav.bump_subs();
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
    let auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();

    let mut subs_with_ts = use_signal(|| ctx.store.subscriptions_with_added_at());
    let mut interaction_stats = use_signal(|| ctx.store.channel_interaction_stats());
    let mut history_total = use_signal(|| ctx.store.history_count());
    let mut whitelist = use_signal(|| ctx.store.subscription_whitelist());
    let mut rules = use_signal(|| ctx.store.sub_cleanup_rules());
    let mut audits = use_signal(HashMap::<String, ChannelAudit>::new);

    let mut filter = use_signal(|| "all");
    let mut sort_mode = use_signal(|| "name".to_string());
    let mut search_query = use_signal(String::new);
    let mut selected = use_signal(HashSet::<String>::new);

    let mut scanning = use_signal(|| false);
    let mut scan_progress = use_signal(|| (0usize, 0usize));
    let mut scan_cancel = use_signal(|| Arc::new(AtomicBool::new(false)));

    let removing = use_signal(|| false);
    let remove_progress = use_signal(|| (0usize, 0usize));
    let remove_cancel = use_signal(|| Arc::new(AtomicBool::new(false)));

    let mut confirm_batch = use_signal(|| None::<(String, Vec<String>)>);
    let mut status_banner = use_signal(|| None::<(bool, String)>);
    let mut recent_unsubscribed = use_signal(Vec::<Subscription>::new);

    let mut prev_subs_ver = use_signal(|| *nav.subs_ver.peek());
    let ctx_sync = ctx.clone();
    use_effect(move || {
        let ver = *nav.subs_ver.read();
        if ver != *prev_subs_ver.peek() {
            prev_subs_ver.set(ver);
            subs_with_ts.set(ctx_sync.store.subscriptions_with_added_at());
            interaction_stats.set(ctx_sync.store.channel_interaction_stats());
            history_total.set(ctx_sync.store.history_count());
        }
    });

    let ui_lang = nav.settings.read().ui_language.clone();
    let signed_in = *auth.signed_in.read();
    let cur_rules = rules.read().clone();
    let wl = whitelist.read().clone();
    let aud_map = audits.read().clone();
    let stats_map = interaction_stats.read().clone();
    let hist_count = *history_total.read();
    let now = now_unix();

    let mut evaluated: Vec<EvaluatedChannel> = subs_with_ts
        .read()
        .iter()
        .map(|(sub, added_at)| {
            let stats = stats_map
                .get(&sub.channel_id)
                .cloned()
                .unwrap_or(ChannelInteractionStats {
                    channel_id: sub.channel_id.clone(),
                    watched_videos: 0,
                    total_watch_secs: 0.0,
                    last_watched_at: None,
                    subscribed_at: *added_at,
                });
            let audit = aud_map.get(&sub.channel_id).cloned();
            let is_protected = wl.contains(&sub.channel_id);
            let reasons = evaluate_cleanup_reasons(
                &cur_rules,
                &stats,
                audit.as_ref(),
                is_protected,
                now,
            );
            let matches_rule = reasons.matches_any(&cur_rules, is_protected);
            EvaluatedChannel {
                sub: sub.clone(),
                added_at: *added_at,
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
            || e.sub.channel_id.to_lowercase().contains(&q_lower)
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

    let visible_ids: Vec<String> = evaluated.iter().map(|e| e.sub.channel_id.clone()).collect();
    let matching_ids: Vec<String> = subs_with_ts
        .read()
        .iter()
        .filter_map(|(sub, added_at)| {
            let st = stats_map
                .get(&sub.channel_id)
                .cloned()
                .unwrap_or(ChannelInteractionStats {
                    channel_id: sub.channel_id.clone(),
                    subscribed_at: *added_at,
                    ..Default::default()
                });
            let aud = aud_map.get(&sub.channel_id);
            let prot = wl.contains(&sub.channel_id);
            let r = evaluate_cleanup_reasons(&cur_rules, &st, aud, prot, now);
            r.matches_any(&cur_rules, prot).then(|| sub.channel_id.clone())
        })
        .collect();

    let sel_set = selected.read().clone();
    let sel_count = sel_set.len();
    let is_scanning = scanning();
    let is_removing = removing();
    let (s_done, s_total) = scan_progress();
    let (r_done, r_total) = remove_progress();
    let subs_by_id: HashMap<String, Subscription> = subs_with_ts
        .read()
        .iter()
        .map(|(s, _)| (s.channel_id.clone(), s.clone()))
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
                            onclick: move |_| {
                                scan_cancel.peek().store(true, Ordering::Relaxed);
                            },
                            IconClose { size: 15 }
                            span { {tr(&ui_lang, "Stop")} }
                        }
                    } else {
                        button {
                            class: "btn btn-primary",
                            disabled: is_removing,
                            onclick: {
                                let store = ctx.store.clone();
                                let yt = ctx.yt.clone();
                                let lang = ui_lang.clone();
                                move |_| {
                                    if *scanning.peek() || *removing.peek() {
                                        return;
                                    }
                                    let cancel_flag = Arc::new(AtomicBool::new(false));
                                    scan_cancel.set(Arc::clone(&cancel_flag));
                                    scanning.set(true);
                                    status_banner.set(None);
                                    confirm_batch.set(None);
                                    let store = store.clone();
                                    let yt = yt.clone();
                                    let lang = lang.clone();
                                    spawn(async move {
                                        if yt.is_signed_in() {
                                            if let Ok(remote_subs) = yt.subscribed_channels().await {
                                                store.merge_remote_subscriptions(&remote_subs);
                                            }
                                            if !cancel_flag.load(Ordering::Relaxed)
                                                && yt.is_signed_in()
                                                && let Ok(remote_hist) = yt.remote_history_pages(3).await
                                            {
                                                store.merge_remote_history(&remote_hist);
                                            }
                                        }
                                        let list = store.subscriptions_with_added_at();
                                        subs_with_ts.set(list.clone());
                                        interaction_stats.set(store.channel_interaction_stats());
                                        history_total.set(store.history_count());
                                        nav.bump_subs();

                                        let total = list.len();
                                        scan_progress.set((0, total));
                                        if total == 0 || cancel_flag.load(Ordering::Relaxed) {
                                            scanning.set(false);
                                            return;
                                        }

                                        let sem = Arc::new(Semaphore::new(6));
                                        let mut set = JoinSet::new();
                                        for (sub, _) in list {
                                            let yt = yt.clone();
                                            let sem = Arc::clone(&sem);
                                            let cancel = Arc::clone(&cancel_flag);
                                            let cid = sub.channel_id;
                                            set.spawn(async move {
                                                if cancel.load(Ordering::Relaxed) {
                                                    return None;
                                                }
                                                let Ok(_permit) = sem.acquire_owned().await else {
                                                    return None;
                                                };
                                                if cancel.load(Ordering::Relaxed) {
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
                                            done += 1;
                                            scan_progress.set((done, total));
                                            if let Ok(Some(audit)) = res {
                                                match &audit.health {
                                                    ChannelHealth::Active => {
                                                        active_cnt += 1;
                                                        if let Some(name) = audit.name.as_deref()
                                                            && !name.is_empty()
                                                        {
                                                            store.subscribe(
                                                                &audit.channel_id,
                                                                name,
                                                                audit.avatar.as_deref(),
                                                            );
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
                                        subs_with_ts.set(store.subscriptions_with_added_at());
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
                                        status_banner.set(Some((false, msg)));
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
                            value: "{cur_rules.inactive_watch_days}",
                            onchange: {
                                let store = ctx.store.clone();
                                move |e| {
                                    if let Ok(days) = e.value().parse::<u32>() {
                                        let mut next = rules.peek().clone();
                                        next.inactive_watch_days = days;
                                        store.save_sub_cleanup_rules(&next);
                                        rules.set(next);
                                    }
                                }
                            },
                            option { value: "30", {tr(&ui_lang, "30 days")} }
                            option { value: "60", {tr(&ui_lang, "60 days")} }
                            option { value: "90", {tr(&ui_lang, "90 days")} }
                            option { value: "180", {tr(&ui_lang, "180 days")} }
                            option { value: "365", {tr(&ui_lang, "365 days")} }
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
                if cur_rules.remove_low_interaction && hist_count == 0 {
                    div { class: "sub-mgr-warn",
                        {tr(&ui_lang, "No watch history yet. Watch or sync history first to avoid removing channels by mistake.")}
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
                            onclick: move |_| remove_cancel.peek().store(true, Ordering::Relaxed),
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
                                let store = ctx.store.clone();
                                let yt = ctx.yt.clone();
                                let aud_snap = aud_map.clone();
                                let subs_snap = subs_by_id.clone();
                                let lang = ui_lang.clone();
                                move |_| {
                                    confirm_batch.set(None);
                                    execute_unsubscribe_batch(UnsubBatch {
                                        store: store.clone(),
                                        yt: yt.clone(),
                                        signed_in,
                                        ids: pending_ids.clone(),
                                        audits_snapshot: aud_snap.clone(),
                                        subs_snapshot: subs_snap.clone(),
                                        nav,
                                        removing,
                                        remove_progress,
                                        remove_cancel,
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
                            let uid = undone.channel_id.clone();
                            let uname = undone.name.clone();
                            let uav = undone.avatar.clone();
                            let store = ctx.store.clone();
                            let yt = ctx.yt.clone();
                            rsx! {
                                div { key: "undo-{uid}", class: "sub-mgr-undo-chip",
                                    span { "{uname}" }
                                    button {
                                        class: "btn",
                                        style: "padding: 4px 10px; font-size: 12px;",
                                        onclick: move |_| {
                                            let uid = uid.clone();
                                            let uname = uname.clone();
                                            let uav = uav.clone();
                                            let store = store.clone();
                                            let yt = yt.clone();
                                            spawn(async move {
                                                let ok = if signed_in {
                                                    yt.set_subscribed(&uid, true).await.is_ok()
                                                } else {
                                                    true
                                                };
                                                if ok {
                                                    store.subscribe(&uid, &uname, uav.as_deref());
                                                    recent_unsubscribed.write().retain(|x| x.channel_id != uid);
                                                    nav.bump_subs();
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
                            let cid = entry.sub.channel_id.clone();
                            let cname = entry.sub.name.clone();
                            let cav = entry.sub.avatar.clone();
                            let is_checked = sel_set.contains(&cid);
                            let is_protected = entry.is_protected;
                            let is_banned = entry.reasons.is_banned;
                            let init = channel_initial(&cname);
                            let last_watch_str = entry
                                .stats
                                .last_watched_at
                                .map(relative_from_ts)
                                .unwrap_or_else(|| tr(&ui_lang, "Never watched").to_string());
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
                                "{} {} · {}: {} · {}: {}",
                                entry.stats.watched_videos,
                                tr(&ui_lang, "watched"),
                                tr(&ui_lang, "Last watched"),
                                last_watch_str,
                                tr(&ui_lang, "Latest upload"),
                                upload_str,
                            );

                            let cid_chk = cid.clone();
                            let cid_nav = cid.clone();
                            let cid_prot = cid.clone();
                            let cid_del = cid.clone();
                            let cname_del = cname.clone();
                            let subs_since = relative_from_ts(entry.added_at);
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
                                            div { class: "card-sub", "{stats_line} · {subs_since}" }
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
                                                    store.set_subscription_whitelisted(&cid_prot, next_prot);
                                                    whitelist.set(store.subscription_whitelist());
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
