use crate::icons::{Icon, draw_icon, icon_button};
use crate::state::{AppEvent, FeedSnapshot, Route};
use crate::theme::Palette;
use crate::ui::cards::CardsState;
use crate::ui::shared::{self, UiEnv};
use eframe::egui::{
    self, Align, Align2, Color32, ComboBox, CornerRadius, CursorIcon, FontId, Frame, Layout,
    Margin, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Vec2, pos2, vec2,
};
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use yt_core::json::now_unix;
use yt_core::{ChannelAudit, ChannelHealth, ChannelItem, Item, Page, VideoItem};
use yt_store::{
    ChannelInteractionStats, CleanupMatch, SubCleanupRules, evaluate_cleanup_reasons, is_filtered,
};

const MAX_SUBS_ITEMS: usize = 240;
const GRID_MIN_CARD_W: f32 = 280.0;
const GRID_GAP: f32 = 14.0;
const INFINITE_SCROLL_THRESHOLD: f32 = 320.0;
const MAX_RECENT_UNDO: usize = 12;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SubsTab {
    #[default]
    Feed,
    Manage,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MgrFilter {
    #[default]
    All,
    Banned,
    Low,
    Inactive,
    Protected,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MgrSort {
    #[default]
    Name,
    LeastWatched,
    MostWatched,
    OldestUpload,
    BannedFirst,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SubsFetchKey {
    auth_ver: u64,
    reload_tick: u64,
    region: String,
    language: String,
}

struct StripChannel {
    id: String,
    name: String,
    avatar: Option<String>,
}

struct EvaluatedChannel {
    sub: ChannelItem,
    stats: ChannelInteractionStats,
    audit: Option<ChannelAudit>,
    is_protected: bool,
    reasons: CleanupMatch,
    matches_rule: bool,
}

enum SubsEvent {
    FeedLoaded {
        seq: u64,
        auth_ver: u64,
        res: Result<Page, String>,
    },
    FeedMoreLoaded {
        seq: u64,
        auth_ver: u64,
        res: Result<Page, String>,
    },
    ScanHistoryLoaded {
        seq: u64,
        auth_gen: u64,
        stats: HashMap<String, ChannelInteractionStats>,
        history_total: usize,
    },
    ScanProgress {
        seq: u64,
        auth_gen: u64,
        done: usize,
        total: usize,
    },
    ScanChannelAudited {
        seq: u64,
        auth_gen: u64,
        done: usize,
        total: usize,
        audit: ChannelAudit,
    },
    ScanFinished {
        seq: u64,
        auth_gen: u64,
        banner: Option<(bool, String)>,
        aborted_by_auth: bool,
    },
    RemoveStep {
        seq: u64,
        auth_gen: u64,
        done: usize,
        total: usize,
        removed_channel: Option<ChannelItem>,
        is_known_banned: bool,
    },
    RemoveFinished {
        seq: u64,
        auth_gen: u64,
        ok_count: usize,
        fail_count: usize,
        total: usize,
        cancelled: bool,
        last_err: String,
        auth_changed: bool,
    },
    UndoDone {
        auth_ver: u64,
        auth_gen: u64,
        channel: ChannelItem,
        res: Result<(), String>,
    },
}

fn is_unwatched(v: &VideoItem) -> bool {
    v.watched_percent.is_none_or(|p| p < 90)
}

fn matches_channel_filter(v: &VideoItem, filter: &Option<(String, String)>) -> bool {
    let Some((cid, cname)) = filter else {
        return true;
    };
    if !cid.is_empty() && v.channel_id.as_deref() == Some(cid.as_str()) {
        return true;
    }
    !cname.is_empty() && v.channel_name.eq_ignore_ascii_case(cname)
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

struct SubManagerState {
    initialized: bool,
    loaded_acc_key: String,
    loaded_page_id: Option<String>,
    interaction_stats: HashMap<String, ChannelInteractionStats>,
    history_total: usize,
    whitelist: HashSet<String>,
    rules: SubCleanupRules,
    audits: HashMap<String, ChannelAudit>,
    filter: MgrFilter,
    sort_mode: MgrSort,
    search_query: String,
    selected: HashSet<String>,
    scanning: bool,
    scan_progress: (usize, usize),
    scan_cancel: Arc<AtomicBool>,
    scan_seq: u64,
    removing: bool,
    remove_progress: (usize, usize),
    remove_cancel: Arc<AtomicBool>,
    remove_seq: u64,
    confirm_batch: Option<(String, Vec<String>)>,
    status_banner: Option<(bool, String)>,
    recent_unsubscribed: Vec<ChannelItem>,
    undo_busy: HashSet<String>,
}

impl SubManagerState {
    fn new() -> Self {
        Self {
            initialized: false,
            loaded_acc_key: String::new(),
            loaded_page_id: None,
            interaction_stats: HashMap::new(),
            history_total: 0,
            whitelist: HashSet::new(),
            rules: SubCleanupRules::default(),
            audits: HashMap::new(),
            filter: MgrFilter::All,
            sort_mode: MgrSort::Name,
            search_query: String::new(),
            selected: HashSet::new(),
            scanning: false,
            scan_progress: (0, 0),
            scan_cancel: Arc::new(AtomicBool::new(false)),
            scan_seq: 0,
            removing: false,
            remove_progress: (0, 0),
            remove_cancel: Arc::new(AtomicBool::new(false)),
            remove_seq: 0,
            confirm_batch: None,
            status_banner: None,
            recent_unsubscribed: Vec::new(),
            undo_busy: HashSet::new(),
        }
    }

    fn cancel_active_jobs(&mut self) {
        self.scan_cancel.store(true, Ordering::SeqCst);
        self.remove_cancel.store(true, Ordering::SeqCst);
        self.scan_seq = self.scan_seq.wrapping_add(1);
        self.remove_seq = self.remove_seq.wrapping_add(1);
        self.scanning = false;
        self.removing = false;
    }

    fn sync_account(&mut self, env: &UiEnv<'_>) {
        let acc_key = active_account_key(env);
        let page_id = env.auth.active_page_id.clone();

        if !self.initialized {
            self.initialized = true;
            self.loaded_acc_key = acc_key.clone();
            self.loaded_page_id = page_id;
            self.whitelist = env.svc.store.sub_manager_whitelist_load(&acc_key);
            self.rules = env.svc.store.sub_cleanup_rules();
            return;
        }

        if self.loaded_acc_key != acc_key || self.loaded_page_id != page_id {
            let acc_changed = self.loaded_acc_key != acc_key;
            self.loaded_acc_key = acc_key.clone();
            self.loaded_page_id = page_id;
            if acc_changed {
                self.whitelist = env.svc.store.sub_manager_whitelist_load(&acc_key);
            }
            self.cancel_active_jobs();
            self.selected.clear();
            self.audits.clear();
            self.interaction_stats.clear();
            self.history_total = 0;
            self.confirm_batch = None;
            self.status_banner = None;
            self.recent_unsubscribed.clear();
            self.undo_busy.clear();
        }
    }
}

pub struct SubscriptionsPageState {
    initialized: bool,
    tab: SubsTab,
    selected_channel: Option<(String, String)>,
    unwatched_only: bool,
    yt_items: Vec<VideoItem>,
    yt_cont: Option<String>,
    yt_loading: bool,
    yt_loading_more: bool,
    yt_error: Option<String>,
    yt_more_error: Option<String>,
    yt_reload_tick: u64,
    yt_seq: u64,
    inf_triggered: Option<String>,
    last_subs_auth_ver: Option<u64>,
    last_yt_key: Option<SubsFetchKey>,
    prev_subs: Option<(u64, HashMap<String, String>)>,
    mgr: SubManagerState,
}

impl Default for SubscriptionsPageState {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SubscriptionsPageState {
    fn drop(&mut self) {
        self.mgr.scan_cancel.store(true, Ordering::SeqCst);
        self.mgr.remove_cancel.store(true, Ordering::SeqCst);
    }
}

impl SubscriptionsPageState {
    pub fn new() -> Self {
        Self {
            initialized: false,
            tab: SubsTab::Feed,
            selected_channel: None,
            unwatched_only: false,
            yt_items: Vec::new(),
            yt_cont: None,
            yt_loading: false,
            yt_loading_more: false,
            yt_error: None,
            yt_more_error: None,
            yt_reload_tick: 0,
            yt_seq: 0,
            inf_triggered: None,
            last_subs_auth_ver: None,
            last_yt_key: None,
            prev_subs: None,
            mgr: SubManagerState::new(),
        }
    }

    pub fn handle_custom_event(&mut self, ev: &dyn Any, env: &mut UiEnv<'_>) -> bool {
        let Some(subs_ev) = ev.downcast_ref::<SubsEvent>() else {
            return false;
        };

        match subs_ev {
            SubsEvent::FeedLoaded { seq, auth_ver, res } => {
                if *seq != self.yt_seq {
                    return true;
                }
                match res {
                    Ok(page) => {
                        let mut seen = HashSet::new();
                        let mut videos = Vec::new();
                        for it in &page.items {
                            if videos.len() >= MAX_SUBS_ITEMS {
                                break;
                            }
                            if let Item::Video(v) = it
                                && seen.insert(v.id.clone())
                            {
                                videos.push(v.clone());
                            }
                        }
                        let hit_cap = videos.len() >= MAX_SUBS_ITEMS;
                        let next_cont = if hit_cap {
                            None
                        } else {
                            page.continuation.clone()
                        };
                        if !videos.is_empty() {
                            env.svc.put_feed_snapshot(
                                "subscriptions".to_string(),
                                FeedSnapshot {
                                    auth_ver: *auth_ver,
                                    selected_tab: "youtube".to_string(),
                                    active_chip_title: None,
                                    selected_chip: None,
                                    home_chips: Vec::new(),
                                    items: videos.iter().cloned().map(Item::Video).collect(),
                                    continuation: next_cont.clone(),
                                    updated_at: Instant::now(),
                                },
                            );
                        }
                        self.yt_items = videos;
                        self.yt_cont = next_cont;
                        self.yt_error = None;
                        self.yt_loading = false;
                    }
                    Err(err) => {
                        self.yt_error = Some(err.clone());
                        self.yt_loading = false;
                    }
                }
            }
            SubsEvent::FeedMoreLoaded { seq, auth_ver, res } => {
                if *seq != self.yt_seq {
                    return true;
                }
                self.yt_loading_more = false;
                match res {
                    Ok(page) => {
                        let mut seen: HashSet<String> =
                            self.yt_items.iter().map(|v| v.id.clone()).collect();
                        for it in &page.items {
                            if self.yt_items.len() >= MAX_SUBS_ITEMS {
                                break;
                            }
                            if let Item::Video(v) = it
                                && seen.insert(v.id.clone())
                            {
                                self.yt_items.push(v.clone());
                            }
                        }
                        let hit_cap = self.yt_items.len() >= MAX_SUBS_ITEMS;
                        let next_cont = if hit_cap {
                            None
                        } else {
                            page.continuation.clone()
                        };
                        if !self.yt_items.is_empty() {
                            env.svc.put_feed_snapshot(
                                "subscriptions".to_string(),
                                FeedSnapshot {
                                    auth_ver: *auth_ver,
                                    selected_tab: "youtube".to_string(),
                                    active_chip_title: None,
                                    selected_chip: None,
                                    home_chips: Vec::new(),
                                    items: self.yt_items.iter().cloned().map(Item::Video).collect(),
                                    continuation: next_cont.clone(),
                                    updated_at: Instant::now(),
                                },
                            );
                        }
                        self.yt_cont = next_cont;
                        self.yt_more_error = None;
                    }
                    Err(err) => {
                        self.yt_more_error = Some(err.clone());
                    }
                }
            }
            SubsEvent::ScanHistoryLoaded {
                seq,
                auth_gen,
                stats,
                history_total,
            } => {
                if *seq == self.mgr.scan_seq && env.svc.yt.auth_generation() == *auth_gen {
                    self.mgr.interaction_stats = stats.clone();
                    self.mgr.history_total = *history_total;
                }
            }
            SubsEvent::ScanProgress {
                seq,
                auth_gen,
                done,
                total,
            } => {
                if *seq == self.mgr.scan_seq && env.svc.yt.auth_generation() == *auth_gen {
                    self.mgr.scan_progress = (*done, *total);
                }
            }
            SubsEvent::ScanChannelAudited {
                seq,
                auth_gen,
                done,
                total,
                audit,
            } => {
                if *seq == self.mgr.scan_seq && env.svc.yt.auth_generation() == *auth_gen {
                    self.mgr.scan_progress = (*done, *total);
                    if matches!(audit.health, ChannelHealth::Active)
                        && let Some(name) = audit.name.as_deref()
                        && !name.is_empty()
                    {
                        let mut updated = env
                            .auth
                            .cloud_subscriptions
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
                        env.auth.set_channel_subscribed(updated, true);
                    }
                    self.mgr
                        .audits
                        .insert(audit.channel_id.clone(), audit.clone());
                }
            }
            SubsEvent::ScanFinished {
                seq,
                auth_gen,
                banner,
                aborted_by_auth,
            } => {
                if *seq != self.mgr.scan_seq {
                    return true;
                }
                self.mgr.scanning = false;
                if *aborted_by_auth || env.svc.yt.auth_generation() != *auth_gen {
                    return true;
                }
                env.nav.bump_subs();
                if let Some(b) = banner {
                    self.mgr.status_banner = Some(b.clone());
                }
            }
            SubsEvent::RemoveStep {
                seq,
                auth_gen,
                done,
                total,
                removed_channel,
                is_known_banned,
            } => {
                if *seq != self.mgr.remove_seq || env.svc.yt.auth_generation() != *auth_gen {
                    return true;
                }
                self.mgr.remove_progress = (*done, *total);
                if let Some(ch) = removed_channel {
                    env.auth.set_channel_subscribed(ch.clone(), false);
                    self.mgr.selected.remove(&ch.id);
                    self.mgr.audits.remove(&ch.id);
                    if !*is_known_banned
                        && !self.mgr.recent_unsubscribed.iter().any(|x| x.id == ch.id)
                    {
                        self.mgr.recent_unsubscribed.insert(0, ch.clone());
                        self.mgr.recent_unsubscribed.truncate(MAX_RECENT_UNDO);
                    }
                }
            }
            SubsEvent::RemoveFinished {
                seq,
                auth_gen,
                ok_count,
                fail_count,
                total,
                cancelled,
                last_err,
                auth_changed,
            } => {
                if *seq != self.mgr.remove_seq {
                    return true;
                }
                self.mgr.removing = false;
                if *auth_changed || env.svc.yt.auth_generation() != *auth_gen {
                    return true;
                }
                if *ok_count > 0 {
                    env.svc.feed_snapshots.lock().remove("subscriptions");
                    env.nav.bump_subs();
                }
                let lang = env.lang();
                if *fail_count > 0 {
                    let msg = if lang == "vi" {
                        format!(
                            "Đã hủy {ok_count}/{total} kênh, lỗi {fail_count} kênh ({last_err})"
                        )
                    } else {
                        format!("Unsubscribed {ok_count}/{total}, {fail_count} failed ({last_err})")
                    };
                    self.mgr.status_banner = Some((true, msg));
                } else if *cancelled {
                    let msg = if lang == "vi" {
                        format!("Đã dừng sau khi hủy {ok_count}/{total} kênh")
                    } else {
                        format!("Stopped after unsubscribing {ok_count}/{total} channels")
                    };
                    self.mgr.status_banner = Some((false, msg));
                } else {
                    let msg = if lang == "vi" {
                        format!("Đã hủy đăng ký {ok_count} kênh")
                    } else {
                        format!("Unsubscribed from {ok_count} channel(s)")
                    };
                    self.mgr.status_banner = Some((false, msg));
                }
            }
            SubsEvent::UndoDone {
                auth_ver,
                auth_gen,
                channel,
                res,
            } => {
                self.mgr.undo_busy.remove(&channel.id);
                if env.auth.version != *auth_ver || env.svc.yt.auth_generation() != *auth_gen {
                    return true;
                }
                match res {
                    Ok(()) => {
                        env.auth.set_channel_subscribed(channel.clone(), true);
                        self.mgr.recent_unsubscribed.retain(|x| x.id != channel.id);
                        env.svc.feed_snapshots.lock().remove("subscriptions");
                        env.nav.bump_subs();
                    }
                    Err(err) => {
                        self.mgr.status_banner = Some((true, err.clone()));
                    }
                }
            }
        }

        true
    }

    fn sync_reactive_purge(&mut self, env: &UiEnv<'_>) {
        if !env.auth.signed_in {
            self.prev_subs = None;
            self.selected_channel = None;
            return;
        }

        let ver = env.auth.version;
        let cur_map: HashMap<String, String> = env
            .auth
            .cloud_subscriptions
            .iter()
            .filter(|c| !c.id.is_empty())
            .map(|c| (c.id.clone(), c.name.clone()))
            .collect();

        let dropped: Vec<(String, String)> = match &self.prev_subs {
            Some((prev_ver, prev_map)) if *prev_ver == ver => prev_map
                .iter()
                .filter(|(id, _)| !cur_map.contains_key(*id))
                .map(|(id, name)| (id.clone(), name.clone()))
                .collect(),
            Some(_) => {
                self.selected_channel = None;
                Vec::new()
            }
            None => Vec::new(),
        };

        let same_ver = matches!(self.prev_subs, Some((prev_ver, _)) if prev_ver == ver);
        if !cur_map.is_empty() || same_ver {
            self.prev_subs = Some((ver, cur_map));
        } else {
            self.prev_subs = None;
        }

        if !dropped.is_empty() {
            let dropped_ids: HashSet<&str> = dropped.iter().map(|(id, _)| id.as_str()).collect();
            let dropped_names: Vec<&str> = dropped
                .iter()
                .map(|(_, name)| name.as_str())
                .filter(|n| !n.is_empty())
                .collect();

            self.yt_items.retain(|v| {
                if let Some(cid) = v.channel_id.as_deref().filter(|s| !s.is_empty()) {
                    !dropped_ids.contains(cid)
                } else {
                    !dropped_names
                        .iter()
                        .any(|dn| v.channel_name.eq_ignore_ascii_case(dn))
                }
            });

            let sel_dropped = self.selected_channel.as_ref().is_some_and(|(sid, sname)| {
                (!sid.is_empty() && dropped_ids.contains(sid.as_str()))
                    || (!sname.is_empty()
                        && dropped_names
                            .iter()
                            .any(|dn| sname.eq_ignore_ascii_case(dn)))
            });
            if sel_dropped {
                self.selected_channel = None;
            }
            env.svc.feed_snapshots.lock().remove("subscriptions");
        }
    }

    fn sync_and_load_if_needed(&mut self, env: &UiEnv<'_>) {
        let signed = env.auth.signed_in;
        let ver = env.auth.version;
        let region = env.settings.region.clone();
        let language = env.settings.language.clone();

        if !self.initialized {
            self.initialized = true;
            if signed
                && let Some(snap) = env
                    .svc
                    .get_feed_snapshot("subscriptions", ver)
                    .filter(|s| !s.items.is_empty())
            {
                self.yt_items = snap
                    .items
                    .into_iter()
                    .filter_map(|it| match it {
                        Item::Video(v) => Some(v),
                        _ => None,
                    })
                    .take(MAX_SUBS_ITEMS)
                    .collect();
                self.yt_cont = snap.continuation;
                self.last_yt_key = Some(SubsFetchKey {
                    auth_ver: ver,
                    reload_tick: self.yt_reload_tick,
                    region: region.clone(),
                    language: language.clone(),
                });
            }
        }

        if !signed {
            self.tab = SubsTab::Feed;
            self.last_subs_auth_ver = None;
            self.mgr.cancel_active_jobs();
            if self.last_yt_key.is_some() {
                self.last_yt_key = None;
                self.yt_seq = self.yt_seq.wrapping_add(1);
                self.yt_items.clear();
                self.yt_cont = None;
                self.yt_loading = false;
                self.yt_loading_more = false;
                self.yt_error = None;
                self.yt_more_error = None;
                self.inf_triggered = None;
            }
            return;
        }

        if self.last_subs_auth_ver != Some(ver) {
            self.last_subs_auth_ver = Some(ver);
            if env.auth.cloud_subscriptions.is_empty() {
                crate::actions::refresh_cloud_subscriptions(env.svc);
            }
        }

        if self.tab != SubsTab::Feed {
            return;
        }

        let key = SubsFetchKey {
            auth_ver: ver,
            reload_tick: self.yt_reload_tick,
            region,
            language,
        };
        if self.last_yt_key.as_ref() == Some(&key) {
            return;
        }
        self.last_yt_key = Some(key);

        self.yt_seq = self.yt_seq.wrapping_add(1);
        let seq = self.yt_seq;
        self.yt_loading = true;
        self.yt_loading_more = false;
        self.yt_error = None;
        self.yt_more_error = None;
        self.yt_items.clear();
        self.yt_cont = None;
        self.inf_triggered = None;

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc.yt.subscriptions_feed().await.map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(SubsEvent::FeedLoaded {
                seq,
                auth_ver: ver,
                res,
            })));
        });
    }

    fn start_load_more(&mut self, token: String, env: &UiEnv<'_>) {
        if self.yt_loading_more {
            return;
        }
        let seq = self.yt_seq;
        let auth_ver = env.auth.version;
        self.yt_loading_more = true;
        self.yt_more_error = None;

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .authed_browse_continue(&token)
                .await
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(SubsEvent::FeedMoreLoaded {
                seq,
                auth_ver,
                res,
            })));
        });
    }

    fn start_scan(&mut self, env: &UiEnv<'_>) {
        if self.mgr.scanning || self.mgr.removing || !env.auth.signed_in {
            return;
        }
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.mgr.scan_cancel.store(true, Ordering::SeqCst);
        self.mgr.scan_cancel = Arc::clone(&cancel_flag);
        self.mgr.scan_seq = self.mgr.scan_seq.wrapping_add(1);
        let seq = self.mgr.scan_seq;
        let auth_gen = env.svc.yt.auth_generation();
        let fallback_subs = env.auth.cloud_subscriptions.clone();
        let lang = env.lang().to_string();

        self.mgr.scanning = true;
        self.mgr.scan_progress = (0, fallback_subs.len());
        self.mgr.status_banner = None;
        self.mgr.confirm_batch = None;

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let mut refresh_err: Option<String> = None;
            let channels = match svc.yt.subscribed_channels().await {
                Ok(list) => {
                    if svc.yt.auth_generation() != auth_gen {
                        svc.emit(AppEvent::Custom(Box::new(SubsEvent::ScanFinished {
                            seq,
                            auth_gen,
                            banner: None,
                            aborted_by_auth: true,
                        })));
                        return;
                    }
                    svc.emit(AppEvent::CloudSubscriptions(list.clone()));
                    list
                }
                Err(err) => {
                    if svc.yt.auth_generation() != auth_gen {
                        svc.emit(AppEvent::Custom(Box::new(SubsEvent::ScanFinished {
                            seq,
                            auth_gen,
                            banner: None,
                            aborted_by_auth: true,
                        })));
                        return;
                    }
                    if fallback_subs.is_empty() {
                        svc.emit(AppEvent::Custom(Box::new(SubsEvent::ScanFinished {
                            seq,
                            auth_gen,
                            banner: Some((true, err.to_string())),
                            aborted_by_auth: false,
                        })));
                        return;
                    }
                    refresh_err = Some(err.to_string());
                    fallback_subs
                }
            };

            if !cancel_flag.load(Ordering::Relaxed)
                && let Ok(hist) = svc.yt.remote_history_pages(5).await
            {
                if svc.yt.auth_generation() != auth_gen {
                    svc.emit(AppEvent::Custom(Box::new(SubsEvent::ScanFinished {
                        seq,
                        auth_gen,
                        banner: None,
                        aborted_by_auth: true,
                    })));
                    return;
                }
                let stats = compute_cloud_interaction_stats(&channels, &hist);
                svc.emit(AppEvent::Custom(Box::new(SubsEvent::ScanHistoryLoaded {
                    seq,
                    auth_gen,
                    stats,
                    history_total: hist.len(),
                })));
            }

            let total = channels.len();
            svc.emit(AppEvent::Custom(Box::new(SubsEvent::ScanProgress {
                seq,
                auth_gen,
                done: 0,
                total,
            })));
            if total == 0 || cancel_flag.load(Ordering::Relaxed) {
                svc.emit(AppEvent::Custom(Box::new(SubsEvent::ScanFinished {
                    seq,
                    auth_gen,
                    banner: refresh_err.map(|e| (true, e)),
                    aborted_by_auth: false,
                })));
                return;
            }

            let sem = Arc::new(Semaphore::new(6));
            let mut set = JoinSet::new();
            for sub in channels {
                let yt = svc.yt.clone();
                let sem = Arc::clone(&sem);
                let cancel = Arc::clone(&cancel_flag);
                let cid = sub.id;
                set.spawn(async move {
                    if cancel.load(Ordering::Relaxed) || yt.auth_generation() != auth_gen {
                        return None;
                    }
                    let Ok(_permit) = sem.acquire_owned().await else {
                        return None;
                    };
                    if cancel.load(Ordering::Relaxed) || yt.auth_generation() != auth_gen {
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
                if svc.yt.auth_generation() != auth_gen {
                    set.abort_all();
                    svc.emit(AppEvent::Custom(Box::new(SubsEvent::ScanFinished {
                        seq,
                        auth_gen,
                        banner: None,
                        aborted_by_auth: true,
                    })));
                    return;
                }
                done += 1;
                if let Ok(Some(audit)) = res {
                    match &audit.health {
                        ChannelHealth::Active => active_cnt += 1,
                        ChannelHealth::BannedOrDeleted { .. } => banned_cnt += 1,
                        ChannelHealth::CheckFailed { .. } => err_cnt += 1,
                    }
                    svc.emit(AppEvent::Custom(Box::new(SubsEvent::ScanChannelAudited {
                        seq,
                        auth_gen,
                        done,
                        total,
                        audit,
                    })));
                } else {
                    svc.emit(AppEvent::Custom(Box::new(SubsEvent::ScanProgress {
                        seq,
                        auth_gen,
                        done,
                        total,
                    })));
                }
                if cancel_flag.load(Ordering::Relaxed) {
                    set.abort_all();
                    break;
                }
            }

            let msg = if lang == "vi" {
                format!(
                    "Đã quét {done}/{total} kênh: {active_cnt} hoạt động, {banned_cnt} bị khóa/xóa, {err_cnt} lỗi"
                )
            } else {
                format!(
                    "Scanned {done}/{total}: {active_cnt} active, {banned_cnt} banned/deleted, {err_cnt} failed"
                )
            };
            let banner = match refresh_err {
                Some(err) => Some((true, format!("{err} · {msg}"))),
                None => Some((false, msg)),
            };
            svc.emit(AppEvent::Custom(Box::new(SubsEvent::ScanFinished {
                seq,
                auth_gen,
                banner,
                aborted_by_auth: false,
            })));
        });
    }

    fn start_unsubscribe_batch(
        &mut self,
        ids: Vec<String>,
        subs_snapshot: HashMap<String, ChannelItem>,
        env: &UiEnv<'_>,
    ) {
        if ids.is_empty() || self.mgr.removing || !env.auth.signed_in {
            return;
        }
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.mgr.remove_cancel.store(true, Ordering::SeqCst);
        self.mgr.remove_cancel = Arc::clone(&cancel_flag);
        self.mgr.remove_seq = self.mgr.remove_seq.wrapping_add(1);
        let seq = self.mgr.remove_seq;
        let auth_gen = env.svc.yt.auth_generation();
        let total = ids.len();
        let audits_snapshot = self.mgr.audits.clone();

        self.mgr.removing = true;
        self.mgr.remove_progress = (0, total);
        self.mgr.status_banner = None;

        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let mut ok_count = 0usize;
            let mut fail_count = 0usize;
            let mut last_err = String::new();
            let mut auth_changed = false;

            for (idx, cid) in ids.into_iter().enumerate() {
                if svc.yt.auth_generation() != auth_gen {
                    auth_changed = true;
                    break;
                }
                if cancel_flag.load(Ordering::Relaxed) {
                    break;
                }

                let is_known_banned = audits_snapshot
                    .get(&cid)
                    .is_some_and(|a| matches!(a.health, ChannelHealth::BannedOrDeleted { .. }));

                let succeeded = match svc.yt.set_subscribed(&cid, false).await {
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

                if svc.yt.auth_generation() != auth_gen {
                    auth_changed = true;
                    break;
                }

                let removed_channel = if succeeded {
                    ok_count += 1;
                    Some(
                        subs_snapshot
                            .get(&cid)
                            .cloned()
                            .unwrap_or_else(|| ChannelItem {
                                id: cid.clone(),
                                ..Default::default()
                            }),
                    )
                } else {
                    fail_count += 1;
                    None
                };

                svc.emit(AppEvent::Custom(Box::new(SubsEvent::RemoveStep {
                    seq,
                    auth_gen,
                    done: idx + 1,
                    total,
                    removed_channel,
                    is_known_banned,
                })));

                if idx + 1 < total
                    && !cancel_flag.load(Ordering::Relaxed)
                    && svc.yt.auth_generation() == auth_gen
                {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
            }

            let cancelled = cancel_flag.load(Ordering::Relaxed);
            svc.emit(AppEvent::Custom(Box::new(SubsEvent::RemoveFinished {
                seq,
                auth_gen,
                ok_count,
                fail_count,
                total,
                cancelled,
                last_err,
                auth_changed,
            })));
        });
    }

    fn start_undo(&mut self, channel: ChannelItem, env: &UiEnv<'_>) {
        if self.mgr.undo_busy.contains(&channel.id) || !env.auth.signed_in {
            return;
        }
        self.mgr.undo_busy.insert(channel.id.clone());
        let auth_ver = env.auth.version;
        let auth_gen = env.svc.yt.auth_generation();
        let svc = env.svc.clone();
        svc.rt.clone().spawn(async move {
            let res = svc
                .yt
                .set_subscribed(&channel.id, true)
                .await
                .map_err(|e| e.to_string());
            svc.emit(AppEvent::Custom(Box::new(SubsEvent::UndoDone {
                auth_ver,
                auth_gen,
                channel,
                res,
            })));
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui, cards: &mut CardsState, env: &mut UiEnv<'_>) {
        self.sync_reactive_purge(env);
        self.mgr.sync_account(env);
        self.sync_and_load_if_needed(env);

        let palette = env.palette;

        if !env.auth.signed_in {
            Frame::NONE
                .inner_margin(Margin::symmetric(20, 16))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(env.tr("Subscriptions"))
                            .size(20.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                    shared::empty_state(
                        ui,
                        Icon::Subscriptions,
                        env.tr("Sign in to sync your YouTube subscriptions"),
                        None,
                        palette,
                    );
                    ui.vertical_centered(|ui| {
                        if shared::primary_button(ui, env.tr("Sign in"), palette).clicked() {
                            env.auth.open_add_account();
                        }
                    });
                });
            return;
        }

        let mut trigger_refresh_feed = false;
        let mut trigger_sync_subs = false;

        Frame::NONE
            .inner_margin(Margin {
                left: 20,
                right: 20,
                top: 14,
                bottom: 8,
            })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(env.tr("Subscriptions"))
                            .size(20.0)
                            .strong()
                            .color(palette.text_primary),
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;

                        if self.tab == SubsTab::Feed {
                            let label = if self.yt_loading {
                                env.tr("Refreshing...")
                            } else {
                                env.tr("Refresh")
                            };
                            let clicked = ui
                                .add_enabled_ui(!self.yt_loading, |ui| {
                                    shared::icon_text_button(
                                        ui,
                                        Icon::Refresh,
                                        label,
                                        false,
                                        palette,
                                    )
                                    .clicked()
                                })
                                .inner;
                            if clicked {
                                trigger_refresh_feed = true;
                            }
                        }

                        if shared::icon_text_button(
                            ui,
                            Icon::Refresh,
                            env.tr("Sync Subscriptions"),
                            false,
                            palette,
                        )
                        .clicked()
                        {
                            trigger_sync_subs = true;
                        }
                    });
                });

                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if shared::pill_chip(
                        ui,
                        env.tr("YouTube Feed"),
                        self.tab == SubsTab::Feed,
                        palette,
                    )
                    .clicked()
                    {
                        self.tab = SubsTab::Feed;
                    }
                    if shared::pill_chip(ui, env.tr("Manage"), self.tab == SubsTab::Manage, palette)
                        .clicked()
                    {
                        self.tab = SubsTab::Manage;
                    }
                });
            });

        if trigger_sync_subs {
            crate::actions::refresh_cloud_subscriptions(env.svc);
            let msg = env.tr("Syncing...").to_string();
            env.toast(msg);
        }

        if trigger_refresh_feed {
            env.svc.yt.clear_page_cache();
            env.svc.clear_feed_snapshots();
            self.last_yt_key = None;
            self.yt_reload_tick = self.yt_reload_tick.wrapping_add(1);
            self.sync_and_load_if_needed(env);
        }

        match self.tab {
            SubsTab::Feed => self.show_feed_tab(ui, cards, env),
            SubsTab::Manage => self.show_manage_tab(ui, env),
        }
    }

    fn show_feed_tab(&mut self, ui: &mut egui::Ui, cards: &mut CardsState, env: &mut UiEnv<'_>) {
        let palette = env.palette;
        let mut trigger_retry = false;
        let mut trigger_more: Option<String> = None;

        let strip_channels = build_strip_channels(&env.auth.cloud_subscriptions, &self.yt_items);

        ScrollArea::vertical()
            .id_salt("yt_subs_feed_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::NONE
                    .inner_margin(Margin {
                        left: 20,
                        right: 20,
                        top: 6,
                        bottom: 24,
                    })
                    .show(ui, |ui| {
                        ScrollArea::horizontal()
                            .id_salt("yt_subs_channel_strip")
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;

                                    if unwatched_chip(
                                        ui,
                                        env.tr("Unwatched"),
                                        self.unwatched_only,
                                        palette,
                                    )
                                    .clicked()
                                    {
                                        self.unwatched_only = !self.unwatched_only;
                                    }

                                    if !strip_channels.is_empty() {
                                        let all_label =
                                            format!("{} ({})", env.tr("All"), strip_channels.len());
                                        if shared::pill_chip(
                                            ui,
                                            &all_label,
                                            self.selected_channel.is_none(),
                                            palette,
                                        )
                                        .clicked()
                                        {
                                            self.selected_channel = None;
                                        }

                                        for (idx, sub) in strip_channels.iter().enumerate() {
                                            let active = self
                                                .selected_channel
                                                .as_ref()
                                                .is_some_and(|(sid, sname)| {
                                                    (!sub.id.is_empty() && sid == &sub.id)
                                                        || sname.eq_ignore_ascii_case(&sub.name)
                                                });
                                            ui.push_id(
                                                ("sub_strip", idx, &sub.id, &sub.name),
                                                |ui| {
                                                    if channel_strip_chip(
                                                        ui, sub, active, env, palette,
                                                    )
                                                    .clicked()
                                                    {
                                                        if active {
                                                            self.selected_channel = None;
                                                        } else {
                                                            self.selected_channel = Some((
                                                                sub.id.clone(),
                                                                sub.name.clone(),
                                                            ));
                                                        }
                                                    }
                                                },
                                            );
                                        }
                                    }
                                });
                            });

                        ui.add_space(14.0);

                        if let Some(err) = self.yt_error.clone() {
                            if shared::error_banner(ui, &err, Some(env.tr("Retry")), palette) {
                                trigger_retry = true;
                            }
                            return;
                        }

                        if self.yt_loading {
                            render_skeleton_grid(ui, 8, palette);
                            return;
                        }

                        let visible_yt: Vec<VideoItem> = self
                            .yt_items
                            .iter()
                            .filter(|v| !is_filtered(v, env.settings))
                            .filter(|v| matches_channel_filter(v, &self.selected_channel))
                            .filter(|v| !self.unwatched_only || is_unwatched(v))
                            .cloned()
                            .collect();

                        if visible_yt.is_empty() {
                            if !self.yt_items.is_empty()
                                && (env.settings.hide_shorts
                                    || self.unwatched_only
                                    || self.selected_channel.is_some())
                            {
                                shared::empty_state(
                                    ui,
                                    Icon::Filter,
                                    env.tr("No videos match the active filters."),
                                    None,
                                    palette,
                                );
                            } else {
                                shared::empty_state(
                                    ui,
                                    Icon::Subscriptions,
                                    env.tr("No videos available."),
                                    None,
                                    palette,
                                );
                            }
                        } else {
                            let avail_w = ui.available_width().max(GRID_MIN_CARD_W);
                            let cols =
                                shared::responsive_grid_columns(avail_w, GRID_MIN_CARD_W, GRID_GAP);
                            let card_w = ((avail_w - GRID_GAP * cols.saturating_sub(1) as f32)
                                / cols as f32)
                                .floor()
                                .max(180.0);

                            for (row_idx, row) in visible_yt.chunks(cols).enumerate() {
                                ui.push_id(("subs_row", row_idx), |ui| {
                                    ui.horizontal_top(|ui| {
                                        ui.spacing_mut().item_spacing.x = GRID_GAP;
                                        for v in row {
                                            ui.push_id(("sv", &v.id), |ui| {
                                                cards.video_card(ui, v, card_w, env);
                                            });
                                        }
                                    });
                                });
                                ui.add_space(16.0);
                            }
                        }

                        if let Some(err) = self.yt_more_error.clone() {
                            ui.add_space(8.0);
                            shared::error_banner(ui, &err, None, palette);
                        }

                        if let Some(tok) = self.yt_cont.clone() {
                            let (sentinel_rect, _) =
                                ui.allocate_exact_size(vec2(1.0, 1.0), Sense::hover());
                            let near_bottom = ui.clip_rect().height() > 1.0
                                && sentinel_rect.top()
                                    <= ui.clip_rect().bottom() + INFINITE_SCROLL_THRESHOLD;
                            if near_bottom
                                && env.settings.infinite_scroll
                                && !self.yt_loading
                                && !self.yt_loading_more
                                && self.yt_more_error.is_none()
                                && self.yt_items.len() < MAX_SUBS_ITEMS
                                && self.inf_triggered.as_deref() != Some(tok.as_str())
                            {
                                self.inf_triggered = Some(tok.clone());
                                trigger_more = Some(tok.clone());
                            }

                            ui.add_space(8.0);
                            ui.vertical_centered(|ui| {
                                let label = if self.yt_loading_more {
                                    env.tr("Loading...")
                                } else if self.yt_more_error.is_some() {
                                    env.tr("Retry")
                                } else {
                                    env.tr("Load more")
                                };
                                let clicked = ui
                                    .add_enabled_ui(!self.yt_loading_more, |ui| {
                                        shared::secondary_button(ui, label, palette).clicked()
                                    })
                                    .inner;
                                if clicked {
                                    self.inf_triggered = Some(tok.clone());
                                    trigger_more = Some(tok);
                                }
                            });
                        }
                    });
            });

        if trigger_retry {
            env.svc.yt.clear_page_cache();
            env.svc.clear_feed_snapshots();
            self.last_yt_key = None;
            self.yt_reload_tick = self.yt_reload_tick.wrapping_add(1);
            self.sync_and_load_if_needed(env);
        }
        if let Some(tok) = trigger_more {
            self.start_load_more(tok, env);
        }
    }

    fn show_manage_tab(&mut self, ui: &mut egui::Ui, env: &mut UiEnv<'_>) {
        let palette = env.palette;
        let lang = env.lang().to_string();
        let subs_list = env.auth.cloud_subscriptions.clone();
        let subs_by_id: HashMap<String, ChannelItem> = subs_list
            .iter()
            .map(|s| (s.id.clone(), s.clone()))
            .collect();
        let now = now_unix();

        let mut evaluated: Vec<EvaluatedChannel> = subs_list
            .iter()
            .map(|sub| {
                let stats = self.mgr.interaction_stats.get(&sub.id).cloned().unwrap_or(
                    ChannelInteractionStats {
                        channel_id: sub.id.clone(),
                        watched_videos: 0,
                        total_watch_secs: 0.0,
                        last_watched_at: None,
                        subscribed_at: 0,
                    },
                );
                let audit = self.mgr.audits.get(&sub.id).cloned();
                let is_protected = self.mgr.whitelist.contains(&sub.id);
                let mut reasons = evaluate_cleanup_reasons(
                    &self.mgr.rules,
                    &stats,
                    audit.as_ref(),
                    is_protected,
                    now,
                );
                if self.mgr.history_total == 0 {
                    reasons.is_low_interaction = false;
                }
                let matches_rule = reasons.matches_any(&self.mgr.rules, is_protected);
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
        let count_low = evaluated
            .iter()
            .filter(|e| e.reasons.is_low_interaction)
            .count();
        let count_inactive = evaluated
            .iter()
            .filter(|e| e.reasons.is_inactive_uploads)
            .count();
        let count_protected = evaluated.iter().filter(|e| e.is_protected).count();
        let matching_ids: Vec<String> = evaluated
            .iter()
            .filter(|e| e.matches_rule)
            .map(|e| e.sub.id.clone())
            .collect();
        let count_matching = matching_ids.len();

        let q_lower = self.mgr.search_query.trim().to_lowercase();
        let cur_filter = self.mgr.filter;
        evaluated.retain(|e| {
            let cat_ok = match cur_filter {
                MgrFilter::All => true,
                MgrFilter::Banned => e.reasons.is_banned,
                MgrFilter::Low => e.reasons.is_low_interaction,
                MgrFilter::Inactive => e.reasons.is_inactive_uploads,
                MgrFilter::Protected => e.is_protected,
            };
            if !cat_ok {
                return false;
            }
            q_lower.is_empty()
                || e.sub.name.to_lowercase().contains(&q_lower)
                || e.sub.id.to_lowercase().contains(&q_lower)
        });

        match self.mgr.sort_mode {
            MgrSort::LeastWatched => evaluated.sort_by(|a, b| {
                a.stats
                    .watched_videos
                    .cmp(&b.stats.watched_videos)
                    .then_with(|| a.stats.last_watched_at.cmp(&b.stats.last_watched_at))
                    .then_with(|| a.sub.name.to_lowercase().cmp(&b.sub.name.to_lowercase()))
            }),
            MgrSort::MostWatched => evaluated.sort_by(|a, b| {
                b.stats
                    .watched_videos
                    .cmp(&a.stats.watched_videos)
                    .then_with(|| b.stats.last_watched_at.cmp(&a.stats.last_watched_at))
                    .then_with(|| a.sub.name.to_lowercase().cmp(&b.sub.name.to_lowercase()))
            }),
            MgrSort::OldestUpload => evaluated.sort_by(|a, b| {
                let ua = a
                    .audit
                    .as_ref()
                    .and_then(|x| x.latest_upload_ts)
                    .unwrap_or(i64::MAX);
                let ub = b
                    .audit
                    .as_ref()
                    .and_then(|x| x.latest_upload_ts)
                    .unwrap_or(i64::MAX);
                ua.cmp(&ub)
                    .then_with(|| a.sub.name.to_lowercase().cmp(&b.sub.name.to_lowercase()))
            }),
            MgrSort::BannedFirst => evaluated.sort_by(|a, b| {
                b.reasons
                    .is_banned
                    .cmp(&a.reasons.is_banned)
                    .then_with(|| {
                        b.reasons
                            .is_low_interaction
                            .cmp(&a.reasons.is_low_interaction)
                    })
                    .then_with(|| a.sub.name.to_lowercase().cmp(&b.sub.name.to_lowercase()))
            }),
            MgrSort::Name => evaluated.sort_by_key(|a| a.sub.name.to_lowercase()),
        }

        let visible_ids: Vec<String> = evaluated.iter().map(|e| e.sub.id.clone()).collect();
        let sel_count = self.mgr.selected.len();
        let is_scanning = self.mgr.scanning;
        let is_removing = self.mgr.removing;
        let (s_done, s_total) = self.mgr.scan_progress;
        let (r_done, r_total) = self.mgr.remove_progress;

        let mut start_scan_now = false;
        let mut stop_scan_now = false;
        let mut stop_remove_now = false;
        let mut run_batch_ids: Option<Vec<String>> = None;
        let mut undo_channel: Option<ChannelItem> = None;
        let mut nav_channel: Option<String> = None;
        let mut toggle_protect: Option<(String, bool)> = None;
        let mut save_rules_now = false;

        ScrollArea::vertical()
            .id_salt("yt_subs_manage_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::NONE
                    .inner_margin(Margin {
                        left: 20,
                        right: 20,
                        top: 6,
                        bottom: 24,
                    })
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 12.0;

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.add(
                                TextEdit::singleline(&mut self.mgr.search_query)
                                    .desired_width(240.0)
                                    .hint_text(env.tr("Filter channels...")),
                            );

                            ComboBox::from_id_salt("yt_sub_mgr_sort")
                                .width(185.0)
                                .selected_text(mgr_sort_label(self.mgr.sort_mode, env))
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut self.mgr.sort_mode,
                                        MgrSort::Name,
                                        env.tr("Name A-Z"),
                                    );
                                    ui.selectable_value(
                                        &mut self.mgr.sort_mode,
                                        MgrSort::LeastWatched,
                                        env.tr("Least watched"),
                                    );
                                    ui.selectable_value(
                                        &mut self.mgr.sort_mode,
                                        MgrSort::MostWatched,
                                        env.tr("Most watched"),
                                    );
                                    ui.selectable_value(
                                        &mut self.mgr.sort_mode,
                                        MgrSort::OldestUpload,
                                        env.tr("Oldest upload"),
                                    );
                                    ui.selectable_value(
                                        &mut self.mgr.sort_mode,
                                        MgrSort::BannedFirst,
                                        env.tr("Banned / Deleted first"),
                                    );
                                });

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if is_scanning {
                                    if shared::danger_button(ui, env.tr("Stop"), palette).clicked()
                                    {
                                        stop_scan_now = true;
                                    }
                                    ui.label(
                                        RichText::new(format!("{s_done}/{s_total}"))
                                            .size(12.5)
                                            .color(palette.text_secondary),
                                    );
                                    ui.spinner();
                                } else {
                                    let clicked = ui
                                        .add_enabled_ui(!is_removing, |ui| {
                                            shared::primary_button(
                                                ui,
                                                env.tr("Scan channels"),
                                                palette,
                                            )
                                            .clicked()
                                        })
                                        .inner;
                                    if clicked {
                                        start_scan_now = true;
                                    }
                                }
                            });
                        });

                        ScrollArea::horizontal()
                            .id_salt("yt_sub_mgr_cat_chips")
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    let cats = [
                                        (MgrFilter::All, format!("{} ({count_all})", env.tr("All"))),
                                        (
                                            MgrFilter::Banned,
                                            format!(
                                                "{} ({count_banned})",
                                                env.tr("Banned / Deleted")
                                            ),
                                        ),
                                        (
                                            MgrFilter::Low,
                                            format!(
                                                "{} ({count_low})",
                                                env.tr("Low interaction")
                                            ),
                                        ),
                                        (
                                            MgrFilter::Inactive,
                                            format!(
                                                "{} ({count_inactive})",
                                                env.tr("Inactive uploads")
                                            ),
                                        ),
                                        (
                                            MgrFilter::Protected,
                                            format!(
                                                "{} ({count_protected})",
                                                env.tr("Protected")
                                            ),
                                        ),
                                    ];
                                    for (cat, label) in cats {
                                        if shared::pill_chip(
                                            ui,
                                            &label,
                                            self.mgr.filter == cat,
                                            palette,
                                        )
                                        .clicked()
                                        {
                                            self.mgr.filter = cat;
                                        }
                                    }
                                });
                            });

                        shared::surface_frame(palette).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 10.0;

                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(env.tr("Auto-unsubscribe rules"))
                                        .size(14.0)
                                        .strong()
                                        .color(palette.text_primary),
                                );

                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    let auto_lbl = format!(
                                        "{} ({count_matching})",
                                        env.tr("Auto-unsubscribe")
                                    );
                                    let auto_clicked = ui
                                        .add_enabled_ui(
                                            count_matching > 0 && !is_removing,
                                            |ui| {
                                                shared::danger_button(ui, &auto_lbl, palette)
                                                    .clicked()
                                            },
                                        )
                                        .inner;
                                    if auto_clicked {
                                        let msg = if lang == "vi" {
                                            format!(
                                                "Tự hủy đăng ký {} kênh khớp quy tắc ({} bị khóa/xóa, {} ít tương tác, {} ngưng đăng; bỏ qua {} kênh được bảo vệ)?",
                                                matching_ids.len(),
                                                count_banned,
                                                count_low,
                                                count_inactive,
                                                count_protected,
                                            )
                                        } else {
                                            format!(
                                                "Auto-unsubscribe {} matching channels ({} banned/deleted, {} low interaction, {} inactive; skipping {} protected)?",
                                                matching_ids.len(),
                                                count_banned,
                                                count_low,
                                                count_inactive,
                                                count_protected,
                                            )
                                        };
                                        self.mgr.confirm_batch =
                                            Some((msg, matching_ids.clone()));
                                    }

                                    let sel_lbl = format!(
                                        "{} ({count_matching})",
                                        env.tr("Select matching")
                                    );
                                    let sel_clicked = ui
                                        .add_enabled_ui(
                                            count_matching > 0 && !is_removing,
                                            |ui| {
                                                shared::secondary_button(ui, &sel_lbl, palette)
                                                    .clicked()
                                            },
                                        )
                                        .inner;
                                    if sel_clicked {
                                        for id in &matching_ids {
                                            self.mgr.selected.insert(id.clone());
                                        }
                                    }
                                });
                            });

                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(14.0, 8.0);

                                if ui
                                    .checkbox(
                                        &mut self.mgr.rules.remove_banned,
                                        env.tr("Banned / Deleted"),
                                    )
                                    .changed()
                                {
                                    save_rules_now = true;
                                }

                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    if ui
                                        .checkbox(
                                            &mut self.mgr.rules.remove_low_interaction,
                                            env.tr("Low interaction"),
                                        )
                                        .changed()
                                    {
                                        save_rules_now = true;
                                    }
                                    let mut min_vids = self.mgr.rules.min_watched_videos.max(1);
                                    let prev_min = min_vids;
                                    ComboBox::from_id_salt("yt_sub_mgr_min_watched")
                                        .width(145.0)
                                        .selected_text(watched_threshold_label(min_vids, &lang))
                                        .show_ui(ui, |ui| {
                                            for threshold in [1usize, 2, 3, 5] {
                                                ui.selectable_value(
                                                    &mut min_vids,
                                                    threshold,
                                                    watched_threshold_label(threshold, &lang),
                                                );
                                            }
                                        });
                                    if min_vids != prev_min {
                                        self.mgr.rules.min_watched_videos = min_vids;
                                        save_rules_now = true;
                                    }
                                });

                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    if ui
                                        .checkbox(
                                            &mut self.mgr.rules.remove_inactive_uploads,
                                            env.tr("Inactive uploads"),
                                        )
                                        .changed()
                                    {
                                        save_rules_now = true;
                                    }
                                    let mut days = self.mgr.rules.inactive_upload_days;
                                    let prev_days = days;
                                    ComboBox::from_id_salt("yt_sub_mgr_inactive_days")
                                        .width(105.0)
                                        .selected_text(inactive_days_label(days, env))
                                        .show_ui(ui, |ui| {
                                            for d in [180u32, 365, 730] {
                                                ui.selectable_value(
                                                    &mut days,
                                                    d,
                                                    inactive_days_label(d, env),
                                                );
                                            }
                                        });
                                    if days != prev_days {
                                        self.mgr.rules.inactive_upload_days = days;
                                        save_rules_now = true;
                                    }
                                });
                            });

                            if self.mgr.history_total == 0 {
                                Frame::new()
                                    .fill(palette.warning.gamma_multiply(0.14))
                                    .stroke(Stroke::new(
                                        1.0,
                                        palette.warning.gamma_multiply(0.45),
                                    ))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(10, 8))
                                    .show(ui, |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing.x = 8.0;
                                            let (icon_rect, _) = ui.allocate_exact_size(
                                                Vec2::splat(16.0),
                                                Sense::hover(),
                                            );
                                            draw_icon(
                                                ui.painter(),
                                                icon_rect,
                                                Icon::Warning,
                                                palette.warning,
                                            );
                                            ui.label(
                                                RichText::new(env.tr(
                                                    "No watch history loaded yet. Scan channels to load YouTube watch history first.",
                                                ))
                                                .size(12.5)
                                                .color(palette.text_primary),
                                            );
                                        });
                                    });
                            }
                        });

                        if sel_count > 0 || is_removing {
                            shared::card_frame(palette).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    if is_removing {
                                        ui.spinner();
                                        ui.label(
                                            RichText::new(format!(
                                                "{} {r_done}/{r_total}",
                                                env.tr("Unsubscribing...")
                                            ))
                                            .size(13.0)
                                            .color(palette.text_primary),
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if shared::danger_button(
                                                    ui,
                                                    env.tr("Stop"),
                                                    palette,
                                                )
                                                .clicked()
                                                {
                                                    stop_remove_now = true;
                                                }
                                            },
                                        );
                                    } else {
                                        let sel_text = if lang == "vi" {
                                            format!("Đã chọn {sel_count} kênh")
                                        } else {
                                            format!("{sel_count} selected")
                                        };
                                        ui.label(
                                            RichText::new(sel_text)
                                                .size(13.0)
                                                .strong()
                                                .color(palette.text_primary),
                                        );

                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                ui.spacing_mut().item_spacing.x = 8.0;
                                                let unsub_lbl = format!(
                                                    "{} ({sel_count})",
                                                    env.tr("Unsubscribe selected")
                                                );
                                                if shared::danger_button(ui, &unsub_lbl, palette)
                                                    .clicked()
                                                {
                                                    let ids: Vec<String> =
                                                        self.mgr.selected.iter().cloned().collect();
                                                    let msg = if lang == "vi" {
                                                        format!(
                                                            "Hủy đăng ký {} kênh đã chọn?",
                                                            ids.len()
                                                        )
                                                    } else {
                                                        format!(
                                                            "Unsubscribe from {} selected channels?",
                                                            ids.len()
                                                        )
                                                    };
                                                    self.mgr.confirm_batch = Some((msg, ids));
                                                }
                                                if shared::secondary_button(
                                                    ui,
                                                    env.tr("Deselect"),
                                                    palette,
                                                )
                                                .clicked()
                                                {
                                                    self.mgr.selected.clear();
                                                }
                                                if shared::secondary_button(
                                                    ui,
                                                    env.tr("Select all"),
                                                    palette,
                                                )
                                                .clicked()
                                                {
                                                    for id in &visible_ids {
                                                        self.mgr.selected.insert(id.clone());
                                                    }
                                                }
                                            },
                                        );
                                    }
                                });
                            });
                        }

                        if let Some((confirm_msg, pending_ids)) = self.mgr.confirm_batch.clone() {
                            Frame::new()
                                .fill(palette.danger.gamma_multiply(0.14))
                                .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.55)))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::same(12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.spacing_mut().item_spacing.y = 8.0;
                                    ui.label(
                                        RichText::new(&confirm_msg)
                                            .size(13.0)
                                            .color(palette.text_primary),
                                    );
                                    ui.horizontal(|ui| {
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                ui.spacing_mut().item_spacing.x = 8.0;
                                                let confirm_clicked = ui
                                                    .add_enabled_ui(!is_removing, |ui| {
                                                        shared::danger_button(
                                                            ui,
                                                            env.tr("Confirm unsubscribe"),
                                                            palette,
                                                        )
                                                        .clicked()
                                                    })
                                                    .inner;
                                                if confirm_clicked {
                                                    self.mgr.confirm_batch = None;
                                                    run_batch_ids = Some(pending_ids);
                                                }
                                                if shared::secondary_button(
                                                    ui,
                                                    env.tr("Cancel"),
                                                    palette,
                                                )
                                                .clicked()
                                                {
                                                    self.mgr.confirm_batch = None;
                                                }
                                            },
                                        );
                                    });
                                });
                        }

                        if let Some((is_err, msg)) = self.mgr.status_banner.clone() {
                            let (fill, stroke) = if is_err {
                                (
                                    palette.danger.gamma_multiply(0.14),
                                    Stroke::new(1.0, palette.danger.gamma_multiply(0.45)),
                                )
                            } else {
                                (palette.bg_card, Stroke::new(1.0, palette.border))
                            };
                            Frame::new()
                                .fill(fill)
                                .stroke(stroke)
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(&msg)
                                                .size(13.0)
                                                .color(palette.text_primary),
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if icon_button(
                                                    ui,
                                                    Icon::Close,
                                                    14.0,
                                                    palette.text_secondary,
                                                    env.tr("Close"),
                                                )
                                                .clicked()
                                                {
                                                    self.mgr.status_banner = None;
                                                }
                                            },
                                        );
                                    });
                                });
                        }

                        if !self.mgr.recent_unsubscribed.is_empty() {
                            let recent_top: Vec<ChannelItem> = self
                                .mgr
                                .recent_unsubscribed
                                .iter()
                                .take(4)
                                .cloned()
                                .collect();
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                                for ch in &recent_top {
                                    let busy = self.mgr.undo_busy.contains(&ch.id);
                                    ui.push_id(("undo", &ch.id), |ui| {
                                        Frame::new()
                                            .fill(palette.bg_card)
                                            .stroke(Stroke::new(1.0, palette.border))
                                            .corner_radius(CornerRadius::same(16))
                                            .inner_margin(Margin::symmetric(10, 4))
                                            .show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 8.0;
                                                    ui.label(
                                                        RichText::new(&ch.name)
                                                            .size(12.5)
                                                            .color(palette.text_primary),
                                                    );
                                                    let clicked = ui
                                                        .add_enabled_ui(!busy, |ui| {
                                                            shared::pill_chip(
                                                                ui,
                                                                env.tr("Undo"),
                                                                false,
                                                                palette,
                                                            )
                                                            .clicked()
                                                        })
                                                        .inner;
                                                    if clicked {
                                                        undo_channel = Some(ch.clone());
                                                    }
                                                });
                                            });
                                    });
                                }
                            });
                        }

                        if evaluated.is_empty() {
                            if count_all == 0 {
                                shared::empty_state(
                                    ui,
                                    Icon::Subscriptions,
                                    env.tr("No subscribed channels yet."),
                                    None,
                                    palette,
                                );
                            } else {
                                shared::empty_state(
                                    ui,
                                    Icon::Search,
                                    env.tr("No matching results."),
                                    None,
                                    palette,
                                );
                            }
                        } else {
                            for entry in &evaluated {
                                let cid = &entry.sub.id;
                                let cname = &entry.sub.name;
                                let is_checked = self.mgr.selected.contains(cid);
                                let is_protected = entry.is_protected;
                                let is_banned = entry.reasons.is_banned;

                                let upload_str = match &entry.audit {
                                    Some(a) => match &a.health {
                                        ChannelHealth::BannedOrDeleted { reason } => {
                                            reason.clone()
                                        }
                                        ChannelHealth::CheckFailed { reason } => reason.clone(),
                                        ChannelHealth::Active => a
                                            .latest_upload_text
                                            .clone()
                                            .unwrap_or_else(|| env.tr("No uploads").to_string()),
                                    },
                                    None => env.tr("Not scanned").to_string(),
                                };
                                let stats_line = format!(
                                    "{} {} · {}: {}",
                                    entry.stats.watched_videos,
                                    env.tr("watched"),
                                    env.tr("Latest upload"),
                                    upload_str,
                                );

                                let stroke = if is_checked {
                                    Stroke::new(1.2, palette.accent_blue)
                                } else {
                                    Stroke::new(1.0, palette.border)
                                };

                                ui.push_id(("mgr_row", cid), |ui| {
                                    Frame::new()
                                        .fill(palette.bg_card)
                                        .stroke(stroke)
                                        .corner_radius(CornerRadius::same(12))
                                        .inner_margin(Margin::symmetric(12, 10))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 10.0;

                                                let mut checked = is_checked;
                                                if ui.checkbox(&mut checked, "").changed() {
                                                    if checked {
                                                        self.mgr.selected.insert(cid.clone());
                                                    } else {
                                                        self.mgr.selected.remove(cid);
                                                    }
                                                }

                                                let av = shared::draw_avatar(
                                                    ui,
                                                    entry.sub.avatar.as_deref(),
                                                    cname,
                                                    36.0,
                                                    env.images,
                                                    palette,
                                                );
                                                if !is_banned
                                                    && av
                                                        .on_hover_cursor(CursorIcon::PointingHand)
                                                        .clicked()
                                                {
                                                    nav_channel = Some(cid.clone());
                                                }

                                                let action_reserve = 255.0;
                                                let meta_w =
                                                    (ui.available_width() - action_reserve)
                                                        .max(140.0);
                                                ui.allocate_ui_with_layout(
                                                    vec2(meta_w, 0.0),
                                                    Layout::top_down(Align::LEFT),
                                                    |ui| {
                                                        ui.set_width(meta_w);
                                                        ui.spacing_mut().item_spacing.y = 4.0;
                                                        ui.horizontal_wrapped(|ui| {
                                                            ui.spacing_mut().item_spacing =
                                                                vec2(6.0, 4.0);
                                                            let name_resp = ui.add(
                                                                egui::Label::new(
                                                                    RichText::new(cname)
                                                                        .size(13.5)
                                                                        .strong()
                                                                        .color(if is_banned {
                                                                            palette.text_muted
                                                                        } else {
                                                                            palette.text_primary
                                                                        }),
                                                                )
                                                                .sense(if is_banned {
                                                                    Sense::hover()
                                                                } else {
                                                                    Sense::click()
                                                                }),
                                                            );
                                                            if !is_banned
                                                                && name_resp
                                                                    .on_hover_cursor(
                                                                        CursorIcon::PointingHand,
                                                                    )
                                                                    .clicked()
                                                            {
                                                                nav_channel = Some(cid.clone());
                                                            }

                                                            if is_protected {
                                                                status_pill(
                                                                    ui,
                                                                    env.tr("Protected"),
                                                                    palette.accent_blue,
                                                                );
                                                            }
                                                            if is_banned {
                                                                status_pill(
                                                                    ui,
                                                                    env.tr("Banned / Deleted"),
                                                                    palette.danger,
                                                                );
                                                            } else if matches!(
                                                                entry
                                                                    .audit
                                                                    .as_ref()
                                                                    .map(|a| &a.health),
                                                                Some(ChannelHealth::CheckFailed {
                                                                    ..
                                                                })
                                                            ) {
                                                                status_pill(
                                                                    ui,
                                                                    env.tr("Check failed"),
                                                                    palette.text_muted,
                                                                );
                                                            } else if matches!(
                                                                entry
                                                                    .audit
                                                                    .as_ref()
                                                                    .map(|a| &a.health),
                                                                Some(ChannelHealth::Active)
                                                            ) {
                                                                status_pill(
                                                                    ui,
                                                                    env.tr("Active"),
                                                                    palette.success,
                                                                );
                                                            }
                                                            if entry.reasons.is_low_interaction {
                                                                status_pill(
                                                                    ui,
                                                                    env.tr("Low interaction"),
                                                                    palette.warning,
                                                                );
                                                            }
                                                            if entry.reasons.is_inactive_uploads {
                                                                status_pill(
                                                                    ui,
                                                                    env.tr("Inactive uploads"),
                                                                    palette.warning,
                                                                );
                                                            }
                                                        });

                                                        ui.label(
                                                            RichText::new(&stats_line)
                                                                .size(12.0)
                                                                .color(palette.text_secondary),
                                                        );
                                                    },
                                                );

                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        ui.spacing_mut().item_spacing.x = 6.0;
                                                        let unsub_clicked = ui
                                                            .add_enabled_ui(!is_removing, |ui| {
                                                                shared::danger_button(
                                                                    ui,
                                                                    env.tr("Unsubscribe"),
                                                                    palette,
                                                                )
                                                                .clicked()
                                                            })
                                                            .inner;
                                                        if unsub_clicked {
                                                            let msg = if lang == "vi" {
                                                                format!("Hủy đăng ký kênh {cname}?")
                                                            } else {
                                                                format!(
                                                                    "Unsubscribe from {cname}?"
                                                                )
                                                            };
                                                            self.mgr.confirm_batch =
                                                                Some((msg, vec![cid.clone()]));
                                                        }

                                                        let prot_lbl = if is_protected {
                                                            env.tr("Unprotect")
                                                        } else {
                                                            env.tr("Protect")
                                                        };
                                                        if shared::icon_text_button(
                                                            ui,
                                                            Icon::Shield,
                                                            prot_lbl,
                                                            is_protected,
                                                            palette,
                                                        )
                                                        .clicked()
                                                        {
                                                            toggle_protect =
                                                                Some((cid.clone(), !is_protected));
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                });
                            }
                        }
                    });
            });

        if save_rules_now {
            env.svc.store.save_sub_cleanup_rules(&self.mgr.rules);
        }
        if stop_scan_now {
            self.mgr.scan_cancel.store(true, Ordering::SeqCst);
        }
        if stop_remove_now {
            self.mgr.remove_cancel.store(true, Ordering::SeqCst);
        }
        if start_scan_now {
            self.start_scan(env);
        }
        if let Some((cid, next_prot)) = toggle_protect {
            if next_prot {
                self.mgr.whitelist.insert(cid.clone());
                self.mgr.selected.remove(&cid);
            } else {
                self.mgr.whitelist.remove(&cid);
            }
            let acc_key = active_account_key(env);
            env.svc
                .store
                .sub_manager_whitelist_save(&acc_key, &self.mgr.whitelist);
        }
        if let Some(ids) = run_batch_ids {
            self.start_unsubscribe_batch(ids, subs_by_id, env);
        }
        if let Some(ch) = undo_channel {
            self.start_undo(ch, env);
        }
        if let Some(cid) = nav_channel {
            env.navigate(Route::Channel { channel_id: cid });
        }
    }
}

fn active_account_key(env: &UiEnv<'_>) -> String {
    env.auth
        .active_account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_string()
}

fn build_strip_channels(
    cloud_subs: &[ChannelItem],
    loaded_videos: &[VideoItem],
) -> Vec<StripChannel> {
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    for s in cloud_subs {
        let key = if !s.id.is_empty() {
            s.id.clone()
        } else {
            s.name.to_lowercase()
        };
        if !key.is_empty() && seen.insert(key) {
            merged.push(StripChannel {
                id: s.id.clone(),
                name: s.name.clone(),
                avatar: s.avatar.clone(),
            });
        }
    }
    for v in loaded_videos {
        let key = v
            .channel_id
            .clone()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| v.channel_name.to_lowercase());
        if !key.is_empty() && seen.insert(key) {
            merged.push(StripChannel {
                id: v.channel_id.clone().unwrap_or_default(),
                name: v.channel_name.clone(),
                avatar: v.channel_avatar.clone(),
            });
        }
    }
    merged
}

fn unwatched_chip(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    palette: Palette,
) -> egui::Response {
    let (fill, fg, stroke) = if active {
        (palette.text_primary, palette.bg_canvas, Stroke::NONE)
    } else {
        (
            palette.bg_card,
            palette.text_primary,
            Stroke::new(1.0, palette.border),
        )
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(12.5), fg);
    let icon_w = if active { 14.0 + 5.0 } else { 0.0 };
    let pad_x = 12.0;
    let total_w = pad_x * 2.0 + icon_w + galley.size().x;
    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, 30.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if resp.hovered() && !active {
            palette.bg_card_hover
        } else {
            fill
        };
        ui.painter()
            .rect(rect, CornerRadius::same(15), bg, stroke, StrokeKind::Inside);
        let mut cursor_x = rect.left() + pad_x;
        if active {
            let icon_rect =
                Rect::from_center_size(pos2(cursor_x + 7.0, rect.center().y), Vec2::splat(14.0));
            draw_icon(ui.painter(), icon_rect, Icon::Check, fg);
            cursor_x += 19.0;
        }
        ui.painter().galley(
            pos2(cursor_x, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn channel_strip_chip(
    ui: &mut egui::Ui,
    sub: &StripChannel,
    active: bool,
    env: &UiEnv<'_>,
    palette: Palette,
) -> egui::Response {
    let (fill, fg, stroke) = if active {
        (palette.text_primary, palette.bg_canvas, Stroke::NONE)
    } else {
        (
            palette.bg_card,
            palette.text_primary,
            Stroke::new(1.0, palette.border),
        )
    };

    let display_name = if sub.name.chars().count() > 24 {
        let prefix: String = sub.name.chars().take(23).collect();
        format!("{prefix}…")
    } else {
        sub.name.clone()
    };

    let galley = ui
        .painter()
        .layout_no_wrap(display_name, FontId::proportional(12.5), fg);
    let av_diam = 20.0;
    let pad_l = 6.0;
    let pad_r = 12.0;
    let gap = 7.0;
    let total_w = pad_l + av_diam + gap + galley.size().x + pad_r;
    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, 30.0), Sense::click());

    if ui.is_rect_visible(rect) {
        let bg = if resp.hovered() && !active {
            palette.bg_card_hover
        } else {
            fill
        };
        ui.painter()
            .rect(rect, CornerRadius::same(15), bg, stroke, StrokeKind::Inside);

        let av_rect = Rect::from_center_size(
            pos2(rect.left() + pad_l + av_diam * 0.5, rect.center().y),
            Vec2::splat(av_diam),
        );
        if let Some(url) = sub.avatar.as_deref().filter(|s| !s.trim().is_empty())
            && let Some(tex) = env.images.get_or_load(ui.ctx(), url, 48)
        {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            ui.painter().add(egui::Shape::Rect(
                egui::epaint::RectShape::filled(av_rect, CornerRadius::same(10), Color32::WHITE)
                    .with_texture(tex, uv),
            ));
        } else {
            ui.painter().circle_filled(
                av_rect.center(),
                av_diam * 0.5,
                palette.accent_blue.gamma_multiply(0.32),
            );
            ui.painter().text(
                av_rect.center(),
                Align2::CENTER_CENTER,
                shared::initial_for(&sub.name),
                FontId::proportional(10.0),
                if active {
                    palette.bg_canvas
                } else {
                    palette.text_primary
                },
            );
        }

        ui.painter().galley(
            pos2(
                av_rect.right() + gap,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            fg,
        );
    }

    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if sub.name.chars().count() > 24 {
        resp.on_hover_text(&sub.name)
    } else {
        resp
    }
}

fn status_pill(ui: &mut egui::Ui, label: &str, color: Color32) {
    Frame::new()
        .fill(color.gamma_multiply(0.16))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.45)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(label).size(11.0).color(color));
        });
}

fn mgr_sort_label(sort: MgrSort, env: &UiEnv<'_>) -> &'static str {
    match sort {
        MgrSort::Name => env.tr("Name A-Z"),
        MgrSort::LeastWatched => env.tr("Least watched"),
        MgrSort::MostWatched => env.tr("Most watched"),
        MgrSort::OldestUpload => env.tr("Oldest upload"),
        MgrSort::BannedFirst => env.tr("Banned / Deleted first"),
    }
}

fn watched_threshold_label(threshold: usize, lang: &str) -> String {
    if lang == "vi" {
        format!("< {threshold} video đã xem")
    } else if threshold == 1 {
        "< 1 watched video".to_string()
    } else {
        format!("< {threshold} watched videos")
    }
}

fn inactive_days_label(days: u32, env: &UiEnv<'_>) -> &'static str {
    match days {
        180 => env.tr("180 days"),
        730 => env.tr("730 days"),
        _ => env.tr("365 days"),
    }
}

fn render_skeleton_grid(ui: &mut egui::Ui, count: usize, palette: Palette) {
    let avail_w = ui.available_width().max(GRID_MIN_CARD_W);
    let cols = shared::responsive_grid_columns(avail_w, GRID_MIN_CARD_W, GRID_GAP);
    let card_w = ((avail_w - GRID_GAP * cols.saturating_sub(1) as f32) / cols as f32)
        .floor()
        .max(180.0);
    let thumb_h = (card_w * 9.0 / 16.0).round();
    let rows = count.div_ceil(cols);

    for row in 0..rows {
        let items_in_row = (count - row * cols).min(cols);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GRID_GAP;
            for _ in 0..items_in_row {
                ui.allocate_ui_with_layout(
                    vec2(card_w, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.set_width(card_w);
                        ui.spacing_mut().item_spacing.y = 8.0;
                        let (thumb_rect, _) =
                            ui.allocate_exact_size(vec2(card_w, thumb_h), Sense::hover());
                        ui.painter().rect_filled(
                            thumb_rect,
                            CornerRadius::same(10),
                            palette.bg_card,
                        );

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let (av_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                            ui.painter()
                                .circle_filled(av_rect.center(), 17.0, palette.bg_card);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 6.0;
                                let bar_w = (card_w - 48.0).max(80.0);
                                let (b1, _) =
                                    ui.allocate_exact_size(vec2(bar_w, 13.0), Sense::hover());
                                ui.painter().rect_filled(
                                    b1,
                                    CornerRadius::same(4),
                                    palette.bg_card,
                                );
                                let (b2, _) = ui
                                    .allocate_exact_size(vec2(bar_w * 0.65, 11.0), Sense::hover());
                                ui.painter().rect_filled(
                                    b2,
                                    CornerRadius::same(4),
                                    palette.bg_card,
                                );
                            });
                        });
                    },
                );
            }
        });
        ui.add_space(16.0);
    }
}
