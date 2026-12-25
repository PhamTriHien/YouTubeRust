use crate::error::{Result, YtError};
use crate::json::*;
use crate::json::{is_promo_or_non_watch_command, is_valid_video_id};
use crate::types::*;
use crate::YtClient;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};

pub const INNERTUBE_BASE: &str = "https://www.youtube.com/youtubei/v1";
pub const WEB_CLIENT_VERSION: &str = "2.20260623.01.00";
pub(crate) const INNERTUBE_RETRY_BACKOFF: std::time::Duration =
    std::time::Duration::from_millis(250);

pub(crate) fn is_idempotent_innertube_endpoint(endpoint: &str) -> bool {
    matches!(
        endpoint.trim_start_matches('/'),
        "browse"
            | "next"
            | "search"
            | "player"
            | "get_transcript"
            | "guide"
            | "notification/get_unseen_count"
            | "account/account_menu"
            | "navigation/resolve_url"
    )
}

pub(crate) fn is_retryable_innertube_status(status: u16) -> bool {
    matches!(status, 429 | 502 | 503 | 504)
}
const MULTI_CONT_PREFIX: &str = "ytmr:";
const REG_CONT_PREFIX: &str = "ytreg:";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SearchShardCont {
    gl: Option<String>,
    hl: Option<String>,
    token: String,
}

fn encode_multi_cont(shards: &[SearchShardCont]) -> Option<String> {
    if shards.is_empty() {
        return None;
    }
    let raw = serde_json::to_vec(shards).ok()?;
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
    Some(format!("{MULTI_CONT_PREFIX}{encoded}"))
}

fn decode_multi_cont(token: &str) -> Option<Vec<SearchShardCont>> {
    let payload = token.strip_prefix(MULTI_CONT_PREFIX)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(payload))
        .ok()?;
    let shards: Vec<SearchShardCont> = serde_json::from_slice(&bytes).ok()?;
    (!shards.is_empty()).then_some(shards)
}

fn encode_reg_cont(gl: &str, token: &str) -> String {
    format!("{REG_CONT_PREFIX}{gl}:{token}")
}

fn decode_reg_cont(token: &str) -> Option<(String, String)> {
    let rest = token.strip_prefix(REG_CONT_PREFIX)?;
    let (gl, raw) = rest.split_once(':')?;
    if gl.is_empty() || raw.is_empty() {
        return None;
    }
    Some((gl.to_string(), raw.to_string()))
}

fn item_canonical_key(item: &Item) -> String {
    match item {
        Item::Video(v) => format!("v:{}", v.id),
        Item::Channel(c) => format!("c:{}", c.id),
        Item::Playlist(p) => format!("p:{}", p.id),
        Item::Post(p) => format!("post:{}", p.id),
    }
}

fn interleave_shard_pages(
    shards: Vec<Option<Page>>,
    next_shard_meta: Vec<(Option<String>, Option<String>)>,
) -> Page {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut queues: Vec<VecDeque<Item>> = Vec::with_capacity(shards.len());
    let mut next_conts = Vec::new();
    let mut spelling_correction = None;

    for (page_opt, (gl, hl)) in shards.into_iter().zip(next_shard_meta) {
        let Some(page) = page_opt else {
            continue;
        };
        if spelling_correction.is_none() {
            spelling_correction = page.spelling_correction;
        }
        if let Some(tok) = page.continuation.filter(|t| !t.trim().is_empty()) {
            next_conts.push(SearchShardCont {
                gl,
                hl,
                token: tok,
            });
        }
        queues.push(page.items.into_iter().collect());
    }

    loop {
        let mut progressed = false;
        for q in &mut queues {
            while let Some(item) = q.pop_front() {
                if seen.insert(item_canonical_key(&item)) {
                    items.push(item);
                    progressed = true;
                    break;
                }
            }
        }
        if !progressed {
            break;
        }
    }

    Page {
        items,
        continuation: encode_multi_cont(&next_conts),
        spelling_correction,
    }
}

const EXPLORE: &[(&str, &str)] = &[
    ("Music", "UC-9-kyTW8ZkZNDHQJ6FgpwQ"),
    ("Gaming", "UCOpNcN46UbXVtpKMrmU4Abg"),
    ("News", "UCYfdidRxbB8Qhf0Nx7ioOYw"),
    ("Sports", "UCEgdi0XIXXZ-qJOFPf4JSKw"),
    ("Live", "UC4R8DWoMoI7CAwX8_LjQHig"),
    ("Fashion & Beauty", "UCrpQ4p1Ql_hG8rKXIKM1MOQ"),
    ("Learning", "UCtFRv9O2AHqOZjjynzrv-xg"),
];

pub fn explore_categories() -> &'static [(&'static str, &'static str)] {
    EXPLORE
}

impl YtClient {
    pub(crate) fn web_context_override(
        &self,
        region_override: Option<Option<&str>>,
        lang_override: Option<&str>,
    ) -> Value {
        let cfg = self.config();
        let hl = lang_override.unwrap_or(&cfg.language);
        let mut client = json!({
            "clientName": "WEB",
            "clientVersion": WEB_CLIENT_VERSION,
            "hl": hl,
        });
        let resolved_gl = match region_override {
            Some(ov) => ov.and_then(crate::config::effective_gl),
            None => crate::config::effective_gl(&cfg.region),
        };
        if let Some(gl) = resolved_gl {
            client["gl"] = json!(gl);
        }
        json!({ "client": client })
    }

    pub(crate) fn web_context(&self) -> Value {
        self.web_context_override(None, None)
    }

    pub async fn call_web(&self, endpoint: &str, body: Value) -> Result<Value> {
        self.call_web_localized(endpoint, body, None, None).await
    }

    pub async fn call_web_localized(
        &self,
        endpoint: &str,
        mut body: Value,
        region_override: Option<Option<&str>>,
        lang_override: Option<&str>,
    ) -> Result<Value> {
        body["context"] = self.web_context_override(region_override, lang_override);
        let clean_ep = endpoint.trim_start_matches('/');
        let url = format!("{INNERTUBE_BASE}/{clean_ep}?prettyPrint=false");
        let can_retry = is_idempotent_innertube_endpoint(clean_ep);
        let mut retried = false;
        loop {
            let resp = match self
                .http_client()
                .post(&url)
                .header("X-YouTube-Client-Name", "1")
                .header("X-YouTube-Client-Version", WEB_CLIENT_VERSION)
                .header("Origin", "https://www.youtube.com")
                .json(&body)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) if can_retry && !retried && !e.is_builder() => {
                    retried = true;
                    tokio::time::sleep(INNERTUBE_RETRY_BACKOFF).await;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };

            let status = resp.status().as_u16();
            let text_body = match resp.text().await {
                Ok(t) => t,
                Err(_) if can_retry && !retried => {
                    retried = true;
                    tokio::time::sleep(INNERTUBE_RETRY_BACKOFF).await;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            if status >= 400 {
                if can_retry && !retried && is_retryable_innertube_status(status) {
                    retried = true;
                    tokio::time::sleep(INNERTUBE_RETRY_BACKOFF).await;
                    continue;
                }
                return Err(YtError::HttpStatus {
                    status,
                    url,
                    body: text_body.chars().take(300).collect(),
                });
            }
            let parsed: Value = serde_json::from_str(&text_body)?;
            self.maybe_capture_visitor(&parsed);
            return Ok(parsed);
        }
    }

    pub async fn explore(&self, channel_id: &str) -> Result<Page> {
        let cfg = self.config();
        let cache_key = format!(
            "explore:{}:{}:{}:{}",
            self.auth_generation(),
            cfg.language,
            cfg.region,
            channel_id,
        );
        if let Some(crate::PageCacheValue::Page(cached)) = self.page_cache_get(&cache_key) {
            return Ok(cached);
        }
        let r = self.browse(channel_id, None).await?;
        let page = collect_items(&r);
        self.page_cache_put(cache_key, crate::PageCacheValue::Page(page.clone()));
        Ok(page)
    }

    pub async fn search(&self, query: &str, filter: &SearchFilter) -> Result<Page> {
        let region = self.config().region;
        self.search_in_region(query, filter, &region).await
    }

    pub async fn search_in_region(
        &self,
        query: &str,
        filter: &SearchFilter,
        region: &str,
    ) -> Result<Page> {
        let cfg = self.config();
        let encoded_filter = filter.encode();
        let cache_key = format!(
            "search:{}:{}:{}:{}:{}:{}",
            self.auth_generation(),
            cfg.language,
            cfg.region,
            region.trim(),
            encoded_filter.as_deref().unwrap_or(""),
            query.trim(),
        );
        if let Some(crate::PageCacheValue::Page(cached)) = self.page_cache_get(&cache_key) {
            return Ok(cached);
        }
        let mut body = json!({ "query": query });
        if let Some(p) = encoded_filter {
            body["params"] = json!(p);
        }

        if let Some(gl) = crate::config::effective_gl(region) {
            let r = if crate::config::effective_gl(&cfg.region) == Some(gl) {
                self.call_web_or_tv_prefer_auth("search", body).await?
            } else {
                self.call_web_localized("search", body, Some(Some(gl)), None)
                    .await?
            };
            let mut page = collect_items(&r);
            if let Some(tok) = page.continuation.take() {
                page.continuation = Some(encode_reg_cont(gl, &tok));
            }
            self.page_cache_put(cache_key, crate::PageCacheValue::Page(page.clone()));
            return Ok(page);
        }

        let mut f0 = std::pin::pin!(self.call_web_or_tv_prefer_auth("search", body.clone()));
        let mut f1 = std::pin::pin!(self.call_web_localized(
            "search",
            body.clone(),
            Some(Some("US")),
            Some("en"),
        ));
        let mut f2 = std::pin::pin!(self.call_web_localized(
            "search",
            body.clone(),
            Some(Some("VN")),
            Some("vi"),
        ));
        let mut f3 = std::pin::pin!(self.call_web_localized(
            "search",
            body.clone(),
            Some(Some("JP")),
            Some("ja"),
        ));
        let mut f4 = std::pin::pin!(self.call_web_localized(
            "search",
            body,
            Some(Some("DE")),
            Some("en"),
        ));

        let mut r0: Option<Result<Value>> = None;
        let mut r1: Option<Result<Value>> = None;
        let mut r2: Option<Result<Value>> = None;
        let mut r3: Option<Result<Value>> = None;
        let mut r4: Option<Result<Value>> = None;

        while r0.is_none() {
            tokio::select! {
                res = &mut f0 => { r0 = Some(res); }
                res = &mut f1, if r1.is_none() => { r1 = Some(res); }
                res = &mut f2, if r2.is_none() => { r2 = Some(res); }
                res = &mut f3, if r3.is_none() => { r3 = Some(res); }
                res = &mut f4, if r4.is_none() => { r4 = Some(res); }
            }
        }

        let collect_rest = async {
            while r1.is_none() || r2.is_none() || r3.is_none() || r4.is_none() {
                tokio::select! {
                    res = &mut f1, if r1.is_none() => { r1 = Some(res); }
                    res = &mut f2, if r2.is_none() => { r2 = Some(res); }
                    res = &mut f3, if r3.is_none() => { r3 = Some(res); }
                    res = &mut f4, if r4.is_none() => { r4 = Some(res); }
                }
            }
        };
        let rest_timeout = if matches!(r0, Some(Ok(_))) {
            std::time::Duration::from_millis(1200)
        } else {
            std::time::Duration::from_millis(2500)
        };
        let _ = tokio::time::timeout(rest_timeout, collect_rest).await;

        let results = [r0, r1, r2, r3, r4];
        let meta = vec![
            (None, None),
            (Some("US".to_string()), Some("en".to_string())),
            (Some("VN".to_string()), Some("vi".to_string())),
            (Some("JP".to_string()), Some("ja".to_string())),
            (Some("DE".to_string()), Some("en".to_string())),
        ];
        let mut pages = Vec::with_capacity(results.len());
        let mut first_err = None;
        for res in results {
            match res {
                Some(Ok(v)) => pages.push(Some(collect_items(&v))),
                Some(Err(e)) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                    pages.push(None);
                }
                None => pages.push(None),
            }
        }
        if pages.iter().all(Option::is_none) {
            return Err(first_err.unwrap_or_else(|| {
                YtError::UnexpectedResponse("all search shards failed".into())
            }));
        }
        let page = interleave_shard_pages(pages, meta);
        self.page_cache_put(cache_key, crate::PageCacheValue::Page(page.clone()));
        Ok(page)
    }

    pub async fn search_continue(&self, token: &str) -> Result<Page> {
        if let Some(shards) = decode_multi_cont(token) {
            use futures_util::StreamExt;
            let primary_idx = shards.iter().position(|s| s.gl.is_none()).unwrap_or(0);
            let mut results: Vec<Option<Result<Value>>> = (0..shards.len()).map(|_| None).collect();
            let mut futs = futures_util::stream::FuturesUnordered::new();
            for (idx, shard) in shards.iter().enumerate() {
                let body = json!({ "continuation": shard.token });
                let gl = shard.gl.clone();
                let hl = shard.hl.clone();
                futs.push(async move {
                    let res = if gl.is_none() {
                        self.call_web_or_tv_prefer_auth("search", body).await
                    } else {
                        self.call_web_localized(
                            "search",
                            body,
                            Some(gl.as_deref()),
                            hl.as_deref(),
                        )
                        .await
                    };
                    (idx, res)
                });
            }

            while results[primary_idx].is_none() {
                let Some((idx, res)) = futs.next().await else {
                    break;
                };
                results[idx] = Some(res);
            }

            if !futs.is_empty() {
                let rest_timeout = if matches!(results[primary_idx], Some(Ok(_))) {
                    std::time::Duration::from_millis(1200)
                } else {
                    std::time::Duration::from_millis(2500)
                };
                let _ = tokio::time::timeout(rest_timeout, async {
                    while let Some((idx, res)) = futs.next().await {
                        results[idx] = Some(res);
                    }
                })
                .await;
            }
            drop(futs);

            let mut meta = Vec::with_capacity(shards.len());
            let mut pages = Vec::with_capacity(shards.len());
            let mut first_err = None;
            for (res, shard) in results.into_iter().zip(shards) {
                meta.push((shard.gl, shard.hl));
                match res {
                    Some(Ok(v)) => pages.push(Some(collect_items(&v))),
                    Some(Err(e)) => {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                        pages.push(None);
                    }
                    None => pages.push(None),
                }
            }
            if pages.iter().all(Option::is_none) {
                return Err(first_err.unwrap_or_else(|| {
                    YtError::UnexpectedResponse("all search continuation shards failed".into())
                }));
            }
            return Ok(interleave_shard_pages(pages, meta));
        }

        if let Some((gl, raw)) = decode_reg_cont(token) {
            let body = json!({ "continuation": raw });
            let cfg_region = self.config().region;
            let r = if crate::config::effective_gl(&cfg_region) == Some(gl.as_str()) {
                self.call_web_or_tv_prefer_auth("search", body).await?
            } else {
                self.call_web_localized("search", body, Some(Some(&gl)), None)
                    .await?
            };
            let mut page = collect_items(&r);
            if let Some(next) = page.continuation.take() {
                page.continuation = Some(encode_reg_cont(&gl, &next));
            }
            return Ok(page);
        }

        let r = self
            .call_web_or_tv_prefer_auth("search", json!({ "continuation": token }))
            .await?;
        Ok(collect_items(&r))
    }

    pub async fn suggestions(&self, query: &str) -> Result<Vec<String>> {
        let cfg = self.config();
        let client = self.http_client();
        let gl = crate::config::effective_gl(&cfg.region);
        let mut url = url::Url::parse("https://suggestqueries-clients6.youtube.com/complete/search")
            .map_err(|e| YtError::UnexpectedResponse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs
                .append_pair("client", "youtube")
                .append_pair("ds", "yt")
                .append_pair("hl", &cfg.language);
            if let Some(gl) = gl {
                pairs.append_pair("gl", gl);
            }
            pairs.append_pair("q", query);
        }

        if let Ok(resp) = client.get(url).send().await
            && resp.status().is_success()
            && let Ok(text_body) = resp.text().await
            && let Some(items) = parse_suggestions_jsonp(&text_body)
            && !items.is_empty()
        {
            return Ok(items);
        }

        let mut fallback = url::Url::parse("https://suggestqueries.google.com/complete/search")
            .map_err(|e| YtError::UnexpectedResponse(e.to_string()))?;
        {
            let mut pairs = fallback.query_pairs_mut();
            pairs
                .append_pair("client", "firefox")
                .append_pair("ds", "yt")
                .append_pair("hl", &cfg.language);
            if let Some(gl) = gl {
                pairs.append_pair("gl", gl);
            }
            pairs.append_pair("q", query);
        }

        let v: Value = client.get(fallback).send().await?.json().await?;
        Ok(v.get(1)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn browse(&self, browse_id: &str, params: Option<&str>) -> Result<Value> {
        let mut body = json!({ "browseId": browse_id });
        if let Some(p) = params {
            body["params"] = json!(p);
        }
        self.call_web_or_tv_prefer_auth("browse", body).await
    }

    pub async fn browse_continue(&self, token: &str) -> Result<Page> {
        let r = self
            .call_web_or_tv_prefer_auth("browse", json!({ "continuation": token }))
            .await?;
        Ok(collect_items(&r))
    }

    pub async fn resolve_url(&self, raw_url: &str) -> Result<ResolvedUrl> {
        let normalized = normalize_resolve_url(raw_url);
        let r = self
            .call_web("navigation/resolve_url", json!({ "url": normalized }))
            .await?;
        let ep = r
            .get("endpoint")
            .ok_or_else(|| YtError::UnexpectedResponse("unresolvable url".into()))?;
        extract_resolved_endpoint(ep)
            .ok_or_else(|| YtError::UnexpectedResponse("unsupported url".into()))
    }

    pub async fn channel(&self, channel_id: &str, tab_params: Option<&str>) -> Result<ChannelPage> {
        let cache_key = if tab_params.map(str::trim).filter(|p| !p.is_empty()).is_none() {
            let cfg = self.config();
            Some(format!(
                "channel:{}:{}:{}:{}",
                self.auth_generation(),
                cfg.language,
                cfg.region,
                channel_id,
            ))
        } else {
            None
        };
        if let Some(ref key) = cache_key
            && let Some(crate::PageCacheValue::Channel(cached)) = self.page_cache_get(key)
        {
            return Ok(cached);
        }
        let r = self.browse(channel_id, tab_params).await?;
        let mut info = parse_channel_header_info(channel_id, &r);

        let header = r.get("header").unwrap_or(&r);
        let banner = header
            .pointer("/pageHeaderRenderer/content/pageHeaderViewModel/banner/imageBannerViewModel/image")
            .or_else(|| header.pointer("/c4TabbedHeaderRenderer/banner"))
            .and_then(best_thumb);

        let is_subscribed = find(header, "subscribeButtonViewModel")
            .map(|sb| sb.get("subscribeButtonViewModel").unwrap_or(sb))
            .and_then(|sb| sb.pointer("/subscribeButtonContent/subscribeState/subscribed"))
            .and_then(Value::as_bool)
            .or_else(|| {
                find(header, "subscribeButtonRenderer")
                    .and_then(|sb| sb.get("subscribed"))
                    .and_then(Value::as_bool)
            })
            .unwrap_or(false);

        let mut tabs = Vec::new();
        let mut page = Page::default();
        let mut shelves = Vec::new();
        let mut sort_chips = Vec::new();
        if let Some(arr) = r
            .pointer("/contents/twoColumnBrowseResultsRenderer/tabs")
            .and_then(Value::as_array)
        {
            for t in arr {
                let Some(tr) = t.get("tabRenderer") else {
                    continue;
                };
                let title = s(tr, "/title").unwrap_or_default();
                let selected = tr.get("selected").and_then(Value::as_bool).unwrap_or(false);
                let params = s(tr, "/endpoint/browseEndpoint/params");
                if selected && let Some(content) = tr.get("content") {
                    sort_chips = parse_channel_sort_chips(content);
                    page = collect_items(content);
                    shelves = parse_channel_shelves(content);
                }
                if !title.is_empty() {
                    tabs.push(ChannelTab {
                        title,
                        params,
                        selected,
                    });
                }
            }
        }

        let (
            notification_pref,
            notification_pref_all_params,
            notification_pref_personalized_params,
            notification_pref_none_params,
        ) = parse_notification_preference(header);

        if info.id.is_empty() {
            info.id = channel_id.to_string();
        }
        backfill_channel_meta(&mut page.items, &info);
        for shelf in &mut shelves {
            backfill_channel_meta(&mut shelf.items, &info);
        }

        let res = ChannelPage {
            info,
            banner,
            tabs,
            page,
            shelves,
            is_subscribed,
            sort_chips,
            notification_pref,
            notification_pref_all_params,
            notification_pref_personalized_params,
            notification_pref_none_params,
        };
        if let Some(key) = cache_key {
            self.page_cache_put(key, crate::PageCacheValue::Channel(res.clone()));
        }
        Ok(res)
    }

    pub async fn channel_search(&self, channel_id: &str, query: &str) -> Result<Page> {
        let r = self
            .call_web_or_tv_prefer_auth(
                "browse",
                json!({
                    "browseId": channel_id,
                    "params": "EgZzZWFyY2jyBgQKAloA",
                    "query": query
                }),
            )
            .await?;
        let info = parse_channel_header_info(channel_id, &r);
        let mut page = collect_items(&r);
        backfill_channel_meta(&mut page.items, &info);
        Ok(page)
    }

    pub async fn channel_sort(&self, token: &str) -> Result<Page> {
        self.browse_continue(token).await
    }

    pub async fn audit_channel(&self, channel_id: &str) -> ChannelAudit {
        match self.browse(channel_id, Some("EgZ2aWRlb3PyBgQKAjoA")).await {
            Ok(r) => parse_channel_audit(channel_id, &r),
            Err(YtError::HttpStatus {
                status: status @ (404 | 410),
                ..
            }) => ChannelAudit {
                channel_id: channel_id.to_string(),
                health: ChannelHealth::BannedOrDeleted {
                    reason: format!("HTTP {status}"),
                },
                ..Default::default()
            },
            Err(err) => ChannelAudit {
                channel_id: channel_id.to_string(),
                health: ChannelHealth::CheckFailed {
                    reason: err.to_string(),
                },
                ..Default::default()
            },
        }
    }

    pub async fn playlist(&self, playlist_id: &str) -> Result<PlaylistPage> {
        let clean_id = crate::auth::normalize_playlist_id(playlist_id);
        let cfg = self.config();
        let cache_key = format!(
            "playlist:{}:{}:{}:{}",
            self.auth_generation(),
            cfg.language,
            cfg.region,
            clean_id,
        );
        if let Some(crate::PageCacheValue::Playlist(cached)) = self.page_cache_get(&cache_key) {
            return Ok(cached);
        }
        let browse_res = self.browse(&format!("VL{clean_id}"), None).await;
        let mut info = PlaylistItem {
            id: clean_id.clone(),
            ..Default::default()
        };
        let mut description = None;
        let mut privacy = None;
        let mut is_editable = false;
        let mut videos = Vec::new();
        let mut continuation = None;

        if let Ok(ref r) = browse_res {
            let content = r.get("contents").cloned().unwrap_or(Value::Null);
            let page = collect_items(&content);
            if let Some(md) = r.pointer("/metadata/playlistMetadataRenderer") {
                info.title = s(md, "/title").unwrap_or_default();
            }
            if let Some(h) = r.pointer("/header/pageHeaderRenderer") {
                if info.title.is_empty() {
                    info.title = s(h, "/pageTitle").unwrap_or_default();
                }
                let mut parts = Vec::new();
                find_all(h, "metadataParts", &mut parts);
                let mut non_link_digit_parts = Vec::new();
                for arr in parts.iter().filter_map(|p| p.as_array()) {
                    for p in arr {
                        if let Some(t) = p.pointer("/text/content").and_then(Value::as_str) {
                            let trimmed = t.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if let Some(b) = find(p, "browseEndpoint")
                                .and_then(|b| b.get("browseId"))
                                .and_then(Value::as_str)
                                && b.starts_with("UC")
                            {
                                info.channel_id = Some(b.to_string());
                                let clean_name = trimmed
                                    .strip_prefix("by ")
                                    .or_else(|| trimmed.strip_prefix("của "))
                                    .or_else(|| trimmed.strip_prefix("par "))
                                    .or_else(|| trimmed.strip_prefix("von "))
                                    .unwrap_or(trimmed);
                                info.channel_name = Some(clean_name.to_string());
                            } else if is_video_count_label(trimmed) {
                                info.video_count_text = Some(trimmed.to_string());
                            } else if trimmed.chars().any(|c| c.is_ascii_digit()) {
                                non_link_digit_parts.push(trimmed.to_string());
                            }
                        }
                    }
                }
                if info.video_count_text.is_none() {
                    info.video_count_text = non_link_digit_parts.into_iter().next();
                }
                description = find(h, "descriptionPreviewViewModel")
                    .and_then(|d| d.pointer("/description/content"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
            } else if let Some(h) = r.pointer("/header/playlistHeaderRenderer") {
                info.video_count_text = opt_text(h.get("numVideosText"));
                info.channel_name = opt_text(h.get("ownerText"));
                description = opt_text(h.get("descriptionText"));
            }
            if description.is_none() {
                description = s(r, "/metadata/playlistMetadataRenderer/description");
            }
            privacy = parse_playlist_privacy(r);
            is_editable = is_playlist_editable(&clean_id, r, self.has_web_auth());
            videos = page
                .items
                .into_iter()
                .filter_map(|i| match i {
                    Item::Video(v) => Some(v),
                    _ => None,
                })
                .collect();
            continuation = page.continuation;
        }

        if videos.is_empty()
            && clean_id.starts_with("RD")
            && let Ok(r_next) = self
                .call_web_or_tv_prefer_auth("next", json!({ "playlistId": clean_id }))
                .await
            && let Some(wp) = parse_watch_next("", &r_next).playlist
            && !wp.items.is_empty()
        {
            if info.title.is_empty() && !wp.title.is_empty() {
                info.title = wp.title;
            }
            if info.video_count_text.is_none() {
                info.video_count_text = Some("Mix".into());
            }
            videos = wp.items;
            continuation = None;
            is_editable = false;
        } else {
            browse_res?;
        }

        info.thumbnail = videos.first().map(|v| v.thumbnail.clone());
        info.first_video_id = videos.first().map(|v| v.id.clone());

        let res = PlaylistPage {
            info,
            description,
            privacy,
            videos,
            continuation,
            is_editable,
        };
        self.page_cache_put(cache_key, crate::PageCacheValue::Playlist(res.clone()));
        Ok(res)
    }

    pub async fn playlist_all_videos(
        &self,
        playlist_id: &str,
        max_pages: usize,
    ) -> Result<(PlaylistPage, Vec<VideoItem>)> {
        let page = self.playlist(playlist_id).await?;
        let mut videos = Vec::with_capacity(page.videos.len());
        let mut seen = HashSet::with_capacity(page.videos.len());
        for v in &page.videos {
            let key = v.set_video_id.clone().unwrap_or_else(|| v.id.clone());
            if !v.id.is_empty() && seen.insert(key) {
                videos.push(v.clone());
            }
        }
        let limit = max_pages.clamp(1, 25);
        let mut cont = page.continuation.clone();
        let mut seen_tokens = HashSet::new();
        for _ in 1..limit {
            let Some(token) = cont.take() else {
                break;
            };
            if token.is_empty() || !seen_tokens.insert(token.clone()) {
                break;
            }
            let Ok(next) = self.browse_continue(&token).await else {
                break;
            };
            let mut added = 0usize;
            for item in next.items {
                if let Item::Video(v) = item {
                    let key = v.set_video_id.clone().unwrap_or_else(|| v.id.clone());
                    if !v.id.is_empty() && seen.insert(key) {
                        videos.push(v);
                        added += 1;
                    }
                }
            }
            if added == 0 {
                break;
            }
            cont = next.continuation;
        }
        Ok((page, videos))
    }

    pub async fn watch_next(&self, video_id: &str, playlist_id: Option<&str>) -> Result<WatchInfo> {
        let mut body = json!({
            "videoId": video_id,
            "contentCheckOk": true,
            "racyCheckOk": true,
        });
        if let Some(p) = playlist_id {
            body["playlistId"] = json!(p);
        }
        let r = self.call_web_or_tv_prefer_auth("next", body).await?;
        Ok(parse_watch_next(video_id, &r))
    }

    pub async fn related_continue(&self, token: &str) -> Result<Page> {
        let r = self
            .call_web_or_tv_prefer_auth("next", json!({ "continuation": token }))
            .await?;
        Ok(collect_items(&r))
    }

    pub async fn comments(&self, token: &str) -> Result<CommentPage> {
        let endpoint = if is_post_comments_continuation(token) {
            "browse"
        } else {
            "next"
        };
        let r = self
            .call_web_or_tv_prefer_auth(endpoint, json!({ "continuation": token }))
            .await?;
        Ok(parse_comments(&r))
    }

    pub async fn live_chat(&self, token: &str) -> Result<ChatBatch> {
        match self.live_chat_at(token, false, None).await {
            Ok(batch) => Ok(batch),
            Err(err) => match self.live_chat_at(token, true, None).await {
                Ok(batch) => Ok(batch),
                Err(_) => Err(err),
            },
        }
    }

    pub async fn live_chat_replay(
        &self,
        token: &str,
        offset_ms: Option<u64>,
    ) -> Result<ChatBatch> {
        self.live_chat_at(token, true, offset_ms).await
    }

    pub async fn live_chat_at(
        &self,
        continuation: &str,
        replay: bool,
        offset_ms: Option<u64>,
    ) -> Result<ChatBatch> {
        let endpoint = if replay {
            "live_chat/get_live_chat_replay"
        } else {
            "live_chat/get_live_chat"
        };
        let mut body = json!({ "continuation": continuation });
        if replay && let Some(ms) = offset_ms {
            body["currentPlayerState"] = json!({
                "playerOffsetMs": ms.to_string(),
            });
        }
        let r = self.call_web_prefer_auth(endpoint, body).await?;
        parse_live_chat_response(&r)
    }

    pub async fn shorts_feed(
        &self,
        token: Option<&str>,
        seed: Option<&str>,
    ) -> Result<(Vec<VideoItem>, Option<String>)> {
        let mut ids: Vec<String> = Vec::new();
        let seq = match (token, seed) {
            (Some(t), _) => t.to_string(),
            (None, Some(id)) => {
                if !is_valid_video_id(id) {
                    return Err(YtError::UnexpectedResponse(format!(
                        "invalid shorts seed video ID: {id}"
                    )));
                }
                let mut pb = vec![0x0a, id.len() as u8];
                pb.extend(id.as_bytes());
                base64::engine::general_purpose::URL_SAFE.encode(&pb)
            }
            (None, None) => {
                let body = json!({
                    "params": "CA8%3D",
                    "disablePlayerResponse": true,
                    "inputType": "REEL_WATCH_INPUT_TYPE_SEEDLESS"
                });
                let r = self
                    .call_web_or_tv_prefer_auth("reel/reel_item_watch", body)
                    .await?;
                if let Some(id) = r
                    .pointer("/replacementEndpoint/reelWatchEndpoint/videoId")
                    .and_then(Value::as_str)
                    .filter(|id| is_valid_video_id(id))
                {
                    ids.push(id.to_string());
                }
                r.get("sequenceContinuation")
                    .and_then(Value::as_str)
                    .ok_or_else(|| YtError::UnexpectedResponse("no shorts sequence".into()))?
                    .to_string()
            }
        };
        let s = self
            .call_web_or_tv_prefer_auth("reel/reel_watch_sequence", json!({ "sequenceParams": seq }))
            .await?;
        for e in s
            .get("entries")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if !is_ad(e)
                && let Some(id) = e
                    .pointer("/command/reelWatchEndpoint/videoId")
                    .and_then(Value::as_str)
                    .filter(|id| is_valid_video_id(id))
                && !ids.iter().any(|x| x == id)
            {
                ids.push(id.to_string());
            }
        }
        let cont = s
            .pointer("/continuationEndpoint/continuationCommand/token")
            .and_then(Value::as_str)
            .map(str::to_string);
        let items = ids
            .into_iter()
            .map(|id| VideoItem {
                thumbnail: default_thumb(&id),
                id,
                is_short: true,
                ..Default::default()
            })
            .collect();
        Ok((items, cont))
    }
}

fn is_subscriber_label(text: &str) -> bool {
    let low = text.to_lowercase();
    [
        "subscriber",
        "subscri",
        "người đăng ký",
        "abonn",
        "suscript",
        "iscritt",
        "チャンネル登録",
        "구독자",
        "订阅",
        "подпис",
    ]
    .iter()
    .any(|kw| low.contains(kw))
}

fn is_video_count_label(text: &str) -> bool {
    let low = text.to_lowercase();
    [
        "video",
        "vidéo",
        "vídeo",
        "本の動画",
        "동영상",
        "个视频",
        "видео",
    ]
    .iter()
    .any(|kw| low.contains(kw))
}

fn parse_channel_header_info(channel_id: &str, r: &Value) -> ChannelItem {
    let mut info = ChannelItem {
        id: channel_id.to_string(),
        ..Default::default()
    };
    if let Some(md) = r.pointer("/metadata/channelMetadataRenderer") {
        info.name = s(md, "/title").unwrap_or_default();
        info.description = s(md, "/description");
        info.avatar = md.get("avatar").and_then(best_thumb);
        if let Some(ext) = s(md, "/externalId") {
            info.id = ext;
        }
        info.handle = s(md, "/vanityChannelUrl")
            .and_then(|u| u.rsplit('/').next().map(str::to_string));
    }

    if let Some(ph) = r.pointer("/header/pageHeaderRenderer/content/pageHeaderViewModel") {
        if info.name.is_empty() {
            info.name = s(ph, "/title/dynamicTextViewModel/text/content").unwrap_or_default();
        }
        if info.avatar.is_none() {
            info.avatar = ph
                .pointer("/image/decoratedAvatarViewModel/avatar/avatarViewModel/image")
                .and_then(best_thumb);
        }
        if let Some(rows) = ph
            .pointer("/metadata/contentMetadataViewModel/metadataRows")
            .and_then(Value::as_array)
        {
            let mut other_parts = Vec::new();
            for row in rows {
                for part in row
                    .get("metadataParts")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(t) = part.pointer("/text/content").and_then(Value::as_str) {
                        let t = t.trim();
                        if t.is_empty() {
                            continue;
                        }
                        if t.starts_with('@') {
                            info.handle = Some(t.to_string());
                        } else if is_subscriber_label(t) {
                            info.subscribers_text = Some(t.to_string());
                        } else if is_video_count_label(t) {
                            info.video_count_text = Some(t.to_string());
                        } else if t.chars().any(|c| c.is_ascii_digit()) {
                            other_parts.push(t.to_string());
                        }
                    }
                }
            }
            let mut others = other_parts.into_iter();
            if info.subscribers_text.is_none() {
                info.subscribers_text = others.next();
            }
            if info.video_count_text.is_none() {
                info.video_count_text = others.next();
            }
        }
    } else if let Some(c4) = r.pointer("/header/c4TabbedHeaderRenderer") {
        if info.name.is_empty() {
            info.name = opt_text(c4.get("title")).unwrap_or_default();
        }
        if info.avatar.is_none() {
            info.avatar = c4.get("avatar").and_then(best_thumb);
        }
        info.subscribers_text = opt_text(c4.get("subscriberCountText"));
        info.video_count_text = opt_text(c4.get("videosCountText"));
    }
    info
}

pub(crate) fn parse_channel_audit(channel_id: &str, r: &Value) -> ChannelAudit {
    let info = parse_channel_header_info(channel_id, r);
    let name = (!info.name.trim().is_empty()).then_some(info.name.clone());
    let avatar = info.avatar.clone();
    let subscribers_text = info.subscribers_text.clone();

    if r.pointer("/error/code").and_then(Value::as_u64) == Some(404) {
        let reason = s(r, "/error/message").unwrap_or_else(|| "Channel unavailable".into());
        return ChannelAudit {
            channel_id: info.id,
            health: ChannelHealth::BannedOrDeleted { reason },
            name,
            avatar,
            subscribers_text,
            ..Default::default()
        };
    }

    let mut first_alert_text: Option<String> = None;
    if let Some(alerts) = r.get("alerts").and_then(Value::as_array) {
        for alert in alerts {
            let ar = alert
                .get("alertRenderer")
                .or_else(|| alert.get("alertWithButtonRenderer"))
                .unwrap_or(alert);
            let alert_type = s(ar, "/type").unwrap_or_default();
            let alert_msg = opt_text(ar.get("text"));
            if first_alert_text.is_none() {
                first_alert_text = alert_msg.clone();
            }
            if alert_type.eq_ignore_ascii_case("ERROR") {
                return ChannelAudit {
                    channel_id: info.id,
                    health: ChannelHealth::BannedOrDeleted {
                        reason: alert_msg.unwrap_or_else(|| "Channel unavailable".into()),
                    },
                    name,
                    avatar,
                    subscribers_text,
                    ..Default::default()
                };
            }
        }
    }

    let has_body = r.get("metadata").is_some()
        || r.get("microformat").is_some()
        || r.get("contents").is_some();
    if !has_body {
        let health = match first_alert_text {
            Some(reason) => ChannelHealth::BannedOrDeleted { reason },
            None => ChannelHealth::CheckFailed {
                reason: "Empty channel response".into(),
            },
        };
        return ChannelAudit {
            channel_id: info.id,
            health,
            name,
            avatar,
            subscribers_text,
            ..Default::default()
        };
    }

    let selected_content = r
        .pointer("/contents/twoColumnBrowseResultsRenderer/tabs")
        .and_then(Value::as_array)
        .and_then(|tabs| {
            tabs.iter()
                .filter_map(|t| t.get("tabRenderer"))
                .find(|tr| tr.get("selected").and_then(Value::as_bool) == Some(true))
                .and_then(|tr| tr.get("content"))
        });

    let page = collect_items(selected_content.unwrap_or(r));
    let mut video_count_sample = 0usize;
    let mut latest_upload_ts: Option<i64> = None;
    let mut latest_upload_text: Option<String> = None;
    let mut fallback_text: Option<String> = None;

    for item in page.items {
        let Item::Video(v) = item else {
            continue;
        };
        video_count_sample += 1;
        if fallback_text.is_none() {
            fallback_text = v.published_text.clone();
        }
        if let Some(ts) = v.published_ts
            && latest_upload_ts.is_none_or(|cur| ts > cur)
        {
            latest_upload_ts = Some(ts);
            latest_upload_text = v.published_text.clone();
        }
    }

    ChannelAudit {
        channel_id: info.id,
        health: ChannelHealth::Active,
        latest_upload_ts,
        latest_upload_text: latest_upload_text.or(fallback_text),
        video_count_sample,
        name,
        avatar,
        subscribers_text,
    }
}

fn parse_playlist_privacy(r: &Value) -> Option<PlaylistPrivacy> {
    let parse_str = |raw: &str| -> Option<PlaylistPrivacy> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "PUBLIC" | "PRIVACY_PUBLIC" => Some(PlaylistPrivacy::Public),
            "UNLISTED" | "PRIVACY_UNLISTED" => Some(PlaylistPrivacy::Unlisted),
            "PRIVATE" | "PRIVACY_PRIVATE" => Some(PlaylistPrivacy::Private),
            _ => None,
        }
    };

    if let Some(p) = r
        .pointer("/header/playlistHeaderRenderer/privacy")
        .and_then(Value::as_str)
        .and_then(parse_str)
    {
        return Some(p);
    }

    if let Some(header) = r.get("header") {
        if let Some(p) = find(header, "privacy")
            .and_then(Value::as_str)
            .and_then(parse_str)
        {
            return Some(p);
        }
        if let Some(p) = find(header, "iconType")
            .and_then(Value::as_str)
            .and_then(parse_str)
        {
            return Some(p);
        }
        let mut parts = Vec::new();
        find_all(header, "metadataParts", &mut parts);
        for arr in parts.iter().filter_map(|p| p.as_array()) {
            for part in arr {
                if let Some(t) = part.pointer("/text/content").and_then(Value::as_str)
                    && let Some(p) = parse_str(t)
                {
                    return Some(p);
                }
                if let Some(img) = find(part, "imageName").and_then(Value::as_str)
                    && let Some(p) = parse_str(img)
                {
                    return Some(p);
                }
            }
        }
    }

    if let Some(sidebar) = r.get("sidebar")
        && let Some(p) = find(sidebar, "privacy")
            .and_then(Value::as_str)
            .and_then(parse_str)
    {
        return Some(p);
    }
    None
}

fn parse_channel_shelves(content: &Value) -> Vec<ChannelShelf> {
    fn walk_shelves(v: &Value, out: &mut Vec<ChannelShelf>) {
        match v {
            Value::Object(m) => {
                for (k, child) in m {
                    if is_ad_renderer(k) {
                        continue;
                    }
                    match k.as_str() {
                        "shelfRenderer" => {
                            let title = opt_text(child.get("title")).unwrap_or_default();
                            let items = collect_items(child.get("content").unwrap_or(child)).items;
                            if !items.is_empty() {
                                out.push(ChannelShelf { title, items });
                            }
                        }
                        "richShelfRenderer" => {
                            let title = opt_text(child.get("title")).unwrap_or_default();
                            let items = collect_items(child.get("contents").unwrap_or(child)).items;
                            if !items.is_empty() {
                                out.push(ChannelShelf { title, items });
                            }
                        }
                        "reelShelfRenderer" | "channelFeaturedContentRenderer" => {
                            let title = opt_text(child.get("title")).unwrap_or_default();
                            let items = collect_items(child.get("items").unwrap_or(child)).items;
                            if !items.is_empty() {
                                out.push(ChannelShelf { title, items });
                            }
                        }
                        "frameworkUpdates"
                        | "topbar"
                        | "header"
                        | "engagementPanels"
                        | "menu" => {}
                        _ => walk_shelves(child, out),
                    }
                }
            }
            Value::Array(a) => {
                for child in a {
                    walk_shelves(child, out);
                }
            }
            _ => {}
        }
    }

    let mut shelves = Vec::new();
    walk_shelves(content, &mut shelves);
    shelves
}

fn is_playlist_editable(playlist_id: &str, r: &Value, has_web_auth: bool) -> bool {
    if playlist_id == "LL" || !has_web_auth {
        return false;
    }
    if playlist_id == "WL" {
        return true;
    }
    find(r, "playlistVideoListRenderer")
        .and_then(|p| p.get("isEditable"))
        .and_then(Value::as_bool)
        == Some(true)
        || find(r, "playlistHeaderRenderer")
            .and_then(|p| p.get("isEditable"))
            .and_then(Value::as_bool)
            == Some(true)
        || r.get("header").is_some_and(|h| {
            find(h, "editTitle").is_some() || find(h, "deletePlaylistEndpoint").is_some()
        })
}

pub fn backfill_items_channel_meta(items: &mut [Item], info: &ChannelItem) {
    backfill_channel_meta(items, info);
}

fn backfill_channel_meta(items: &mut [Item], info: &ChannelItem) {
    for it in items.iter_mut() {
        match it {
            Item::Video(v) => {
                if v.channel_name.is_empty() && !info.name.is_empty() {
                    v.channel_name = info.name.clone();
                }
                if v.channel_id.is_none() && !info.id.is_empty() {
                    v.channel_id = Some(info.id.clone());
                }
                if v.channel_avatar.is_none() {
                    v.channel_avatar = info.avatar.clone();
                }
                if !v.is_verified && info.is_verified {
                    v.is_verified = true;
                }
            }
            Item::Post(p) => {
                if p.author.is_empty() && !info.name.is_empty() {
                    p.author = info.name.clone();
                }
                if p.author_id.is_none() && !info.id.is_empty() {
                    p.author_id = Some(info.id.clone());
                }
                if p.author_avatar.is_none() {
                    p.author_avatar = info.avatar.clone();
                }
            }
            _ => {}
        }
    }
}

fn parse_channel_sort_chips(content: &Value) -> Vec<ChannelSortChip> {
    let mut chips = Vec::new();
    let mut bars = Vec::new();
    find_all(content, "feedFilterChipBarRenderer", &mut bars);
    for bar in bars {
        let mut cloud_chips = Vec::new();
        find_all(bar, "chipCloudChipRenderer", &mut cloud_chips);
        for c in cloud_chips {
            let Some(title) = opt_text(c.get("text")) else {
                continue;
            };
            let selected = c
                .get("isSelected")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let token = c
                .pointer("/navigationEndpoint/continuationCommand/token")
                .or_else(|| c.pointer("/navigationEndpoint/continuationEndpoint/continuationCommand/token"))
                .or_else(|| c.pointer("/continuationEndpoint/continuationCommand/token"))
                .or_else(|| find(c, "continuationCommand").and_then(|cc| cc.get("token")))
                .and_then(Value::as_str)
                .map(str::to_string);
            if selected || token.is_some() {
                chips.push(ChannelSortChip {
                    title,
                    token: token.unwrap_or_default(),
                    selected,
                });
            }
        }
    }

    if chips.is_empty() {
        let mut vm_bars = Vec::new();
        find_all(content, "chipBarViewModel", &mut vm_bars);
        for bar in vm_bars {
            let mut vm_chips = Vec::new();
            find_all(bar, "chipViewModel", &mut vm_chips);
            for c in vm_chips {
                let Some(title) = c
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| opt_text(c.get("text")))
                    .filter(|t| !t.is_empty())
                else {
                    continue;
                };
                let selected = c.get("selected").and_then(Value::as_bool).unwrap_or(false);
                let token = c
                    .pointer("/tapCommand/innertubeCommand/continuationCommand/token")
                    .or_else(|| c.pointer("/tapCommand/continuationCommand/token"))
                    .or_else(|| c.pointer("/tapCommand/continuationEndpoint/continuationCommand/token"))
                    .or_else(|| c.pointer("/continuationEndpoint/continuationCommand/token"))
                    .or_else(|| find(c, "continuationCommand").and_then(|cc| cc.get("token")))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if selected || token.is_some() {
                    chips.push(ChannelSortChip {
                        title,
                        token: token.unwrap_or_default(),
                        selected,
                    });
                }
            }
        }
    }
    chips
}

pub fn default_thumb(id: &str) -> String {
    format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")
}

fn parse_json_secs(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && f >= 0.0
    {
        return Some(f as u64);
    }
    v.as_str().and_then(|s| s.trim().parse::<u64>().ok())
}

fn normalize_resolve_url(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if trimmed.starts_with('@') && !trimmed.chars().any(char::is_whitespace) {
        format!("https://www.youtube.com/{trimmed}")
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn extract_resolved_endpoint(ep: &Value) -> Option<ResolvedUrl> {
    if let Some(id) = ep.pointer("/browseEndpoint/browseId").and_then(Value::as_str) {
        if let Some(pl) = id.strip_prefix("VL").filter(|s| !s.is_empty()) {
            return Some(ResolvedUrl::Playlist(pl.to_string()));
        }
        if id.starts_with("UC") {
            return Some(ResolvedUrl::Channel(id.to_string()));
        }
    }
    if let Some(id) = ep
        .pointer("/reelWatchEndpoint/videoId")
        .and_then(Value::as_str)
        .filter(|s| is_valid_video_id(s))
    {
        return Some(ResolvedUrl::Short(id.to_string()));
    }
    if let Some(watch) = ep.get("watchEndpoint")
        && let Some(video_id) = watch
            .get("videoId")
            .and_then(Value::as_str)
            .filter(|s| is_valid_video_id(s))
    {
        let playlist_id = watch
            .get("playlistId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let start_secs = watch.get("startTimeSeconds").and_then(parse_json_secs);
        if playlist_id.is_some() || start_secs.is_some() {
            return Some(ResolvedUrl::VideoAt {
                video_id: video_id.to_string(),
                playlist_id,
                start_secs,
            });
        }
        return Some(ResolvedUrl::Video(video_id.to_string()));
    }
    None
}

fn parse_decimal_seconds(raw: &str) -> Option<u64> {
    let (int_part, frac_part) = raw.split_once('.')?;
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    if int_part.is_empty() {
        Some(0)
    } else {
        int_part.parse::<u64>().ok()
    }
}

fn parse_url_time_param(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(n) = s.parse::<u64>() {
        return Some(n);
    }
    if s.contains(':') {
        let parts: Vec<&str> = s.split(':').collect();
        let parse_int = |p: &str| -> Option<u64> {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse::<u64>().ok()
        };
        let parse_sec = |p: &str| -> Option<u64> {
            if p.contains('.') {
                parse_decimal_seconds(p)
            } else {
                parse_int(p)
            }
        };
        return match parts.as_slice() {
            [m, sec] => parse_int(m)?.checked_mul(60)?.checked_add(parse_sec(sec)?),
            [h, m, sec] => parse_int(h)?
                .checked_mul(3600)?
                .checked_add(parse_int(m)?.checked_mul(60)?)?
                .checked_add(parse_sec(sec)?),
            _ => None,
        };
    }
    let decimal_cand = s.strip_suffix(['s', 'S']).unwrap_or(s);
    if decimal_cand.contains('.') {
        return parse_decimal_seconds(decimal_cand);
    }
    let mut total = 0u64;
    let mut cur = 0u64;
    let mut has_digit = false;
    let mut has_unit = false;
    let mut in_frac = false;
    for c in s.chars() {
        if c.is_ascii_digit() {
            if !in_frac {
                cur = cur.checked_mul(10)?.checked_add(c as u64 - '0' as u64)?;
            }
            has_digit = true;
        } else if c == '.' && !in_frac && has_digit {
            in_frac = true;
        } else {
            if !has_digit {
                return None;
            }
            match c.to_ascii_lowercase() {
                'h' if !in_frac => total = total.checked_add(cur.checked_mul(3600)?)?,
                'm' if !in_frac => total = total.checked_add(cur.checked_mul(60)?)?,
                's' => total = total.checked_add(cur)?,
                _ => return None,
            }
            cur = 0;
            has_digit = false;
            has_unit = true;
            in_frac = false;
        }
    }
    if has_digit {
        total = total.checked_add(cur)?;
    }
    (has_unit || has_digit).then_some(total)
}

fn is_youtube_host(host: &str) -> bool {
    host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtube-nocookie.com"
        || host.ends_with(".youtube-nocookie.com")
}

pub fn parse_youtube_url(input: &str) -> Option<ResolvedUrl> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        let host = trimmed
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if host == "youtu.be" || is_youtube_host(&host) {
            format!("https://{trimmed}")
        } else {
            return None;
        }
    };

    let parsed = url::Url::parse(&normalized).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let is_youtu_be = host == "youtu.be";
    let is_youtube = is_youtube_host(&host);
    if !is_youtu_be && !is_youtube {
        return None;
    }

    let get_param = |name: &str| -> Option<String> {
        parsed
            .query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
            .filter(|v| !v.is_empty())
    };

    let list = get_param("list");
    let start_secs = get_param("t")
        .or_else(|| get_param("start"))
        .or_else(|| {
            parsed.fragment().and_then(|frag| {
                frag.split('&').find_map(|kv| {
                    let (k, v) = kv.split_once('=')?;
                    (k == "t").then(|| v.to_string())
                })
            })
        })
        .and_then(|raw| parse_url_time_param(&raw));

    let make_video = |id: String| -> ResolvedUrl {
        if list.is_some() || start_secs.is_some() {
            ResolvedUrl::VideoAt {
                video_id: id,
                playlist_id: list.clone(),
                start_secs,
            }
        } else {
            ResolvedUrl::Video(id)
        }
    };

    let path = parsed.path();
    let segs: Vec<&str> = path.trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();

    if is_youtu_be {
        if let Some(&seg) = segs.first()
            && is_valid_video_id(seg)
        {
            return Some(make_video(seg.to_string()));
        }
        return None;
    }

    if let Some(&"shorts") = segs.first()
        && let Some(&seg) = segs.get(1)
        && is_valid_video_id(seg)
    {
        return Some(ResolvedUrl::Short(seg.to_string()));
    }

    if let Some(&kind) = segs.first()
        && matches!(kind, "live" | "embed" | "v")
        && let Some(&seg) = segs.get(1)
        && is_valid_video_id(seg)
    {
        return Some(make_video(seg.to_string()));
    }

    if let Some(v) = get_param("v").filter(|v| is_valid_video_id(v)) {
        return Some(make_video(v));
    }

    if let Some(l) = list {
        return Some(ResolvedUrl::Playlist(l));
    }

    if let Some(&"channel") = segs.first()
        && let Some(&id) = segs.get(1)
        && !id.is_empty()
    {
        return Some(ResolvedUrl::Channel(id.to_string()));
    }

    None
}

pub fn collect_items(v: &Value) -> Page {
    let mut page = Page::default();
    walk_items(v, &mut page);
    page
}

fn extract_direct_continuation(v: &Value) -> Option<String> {
    if let Some(conts) = v.get("continuations").and_then(Value::as_array) {
        for c in conts {
            if let Some(t) = c
                .pointer("/nextContinuationData/continuation")
                .and_then(Value::as_str)
            {
                return Some(t.to_string());
            }
        }
    }
    if let Some(contents) = v.get("contents").and_then(Value::as_array) {
        for item in contents {
            if let Some(t) = item
                .get("continuationItemRenderer")
                .and_then(continuation_token)
            {
                return Some(t);
            }
        }
    }
    None
}

fn walk_items(v: &Value, page: &mut Page) {
    match v {
        Value::Object(m) => {
            if m.keys().any(|k| is_ad_marker(k)) {
                return;
            }
            if page.continuation.is_none()
                && (m.contains_key("continuations") || m.contains_key("contents"))
                && let Some(t) = extract_direct_continuation(v)
            {
                page.continuation = Some(t);
            }
            for (k, c) in m {
                if is_ad_renderer(k) {
                    continue;
                }
                match k.as_str() {
                    "videoRenderer"
                    | "compactVideoRenderer"
                    | "gridVideoRenderer"
                    | "playlistVideoRenderer"
                    | "playlistPanelVideoRenderer"
                    | "videoWithContextRenderer" => {
                        if let Some(vi) = parse_video_renderer(c) {
                            page.items.push(Item::Video(vi));
                        }
                    }
                    "videoCardRenderer" => {
                        if let Some(vi) = parse_video_card(c) {
                            page.items.push(Item::Video(vi));
                        }
                    }
                    "backstagePostThreadRenderer" => {
                        if let Some(mut post) = c
                            .pointer("/post/backstagePostRenderer")
                            .or_else(|| c.pointer("/post/sharedPostRenderer"))
                            .and_then(parse_post_renderer)
                        {
                            if post.comments_token.is_none() {
                                post.comments_token = c
                                    .pointer("/comments/backstageCommentsRenderer/continuations/0/nextContinuationData/continuation")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .or_else(|| {
                                        c.get("comments")
                                            .and_then(|cm| find(cm, "continuationItemRenderer"))
                                            .and_then(continuation_token)
                                    })
                                    .or_else(|| {
                                        c.get("comments")
                                            .and_then(|cm| find(cm, "continuationCommand"))
                                            .and_then(|cc| cc.get("token"))
                                            .and_then(Value::as_str)
                                            .map(str::to_string)
                                    });
                            }
                            page.items.push(Item::Post(post));
                        }
                    }
                    "backstagePostRenderer" | "sharedPostRenderer" => {
                        if let Some(post) = parse_post_renderer(c) {
                            page.items.push(Item::Post(post));
                        }
                    }
                    "reelItemRenderer" => {
                        if let Some(vi) = parse_reel_item(c) {
                            page.items.push(Item::Video(vi));
                        }
                    }
                    "shortsLockupViewModel" => {
                        if let Some(vi) = parse_shorts_lockup(c) {
                            page.items.push(Item::Video(vi));
                        }
                    }
                    "tileRenderer" => {
                        if let Some(vi) = parse_tile(c) {
                            page.items.push(Item::Video(vi));
                        }
                    }
                    "nextContinuationData" => {
                        if page.continuation.is_none()
                            && let Some(t) = c.get("continuation").and_then(Value::as_str)
                        {
                            page.continuation = Some(t.to_string());
                        }
                    }
                    "lockupViewModel" => {
                        if let Some(it) = parse_lockup(c) {
                            page.items.push(it);
                        }
                    }
                    "channelRenderer" | "gridChannelRenderer" => {
                        if let Some(ch) = parse_channel_renderer(c) {
                            page.items.push(Item::Channel(ch));
                        }
                    }
                    "playlistRenderer"
                    | "gridPlaylistRenderer"
                    | "radioRenderer"
                    | "compactPlaylistRenderer" => {
                        if let Some(p) = parse_playlist_renderer(c) {
                            page.items.push(Item::Playlist(p));
                        }
                    }
                    "continuationItemRenderer" => {
                        if page.continuation.is_none()
                            && let Some(t) = continuation_token(c)
                        {
                            page.continuation = Some(t);
                        }
                    }
                    "showingResultsForRenderer" | "didYouMeanRenderer" => {
                        if page.spelling_correction.is_none()
                            && let Some(corrected) = opt_text(c.get("correctedQuery"))
                        {
                            page.spelling_correction = Some(corrected);
                        }
                    }
                    "onResponseReceivedCommands" => {
                        if let Some(arr) = c.as_array() {
                            for cmd in arr {
                                if let Some(items) = cmd
                                    .pointer("/appendContinuationItemsAction/continuationItems")
                                    .or_else(|| {
                                        cmd.pointer("/reloadContinuationItemsCommand/continuationItems")
                                    })
                                {
                                    walk_items(items, page);
                                }
                            }
                        }
                    }
                    "frameworkUpdates"
                    | "topbar"
                    | "header"
                    | "engagementPanels"
                    | "playerOverlays"
                    | "menu"
                    | "endScreen" => {}
                    _ => walk_items(c, page),
                }
            }
        }
        Value::Array(a) => {
            if page.continuation.is_none() {
                for item in a {
                    if let Some(t) = item
                        .get("continuationItemRenderer")
                        .and_then(continuation_token)
                    {
                        page.continuation = Some(t);
                        break;
                    }
                    if let Some(t) = item
                        .pointer("/nextContinuationData/continuation")
                        .and_then(Value::as_str)
                    {
                        page.continuation = Some(t.to_string());
                        break;
                    }
                }
            }
            a.iter().for_each(|c| walk_items(c, page));
        }
        _ => {}
    }
}

pub fn continuation_token(c: &Value) -> Option<String> {
    c.pointer("/continuationEndpoint/continuationCommand/token")
        .or_else(|| c.pointer("/button/buttonRenderer/command/continuationCommand/token"))
        .or_else(|| find(c, "continuationCommand").and_then(|x| x.get("token")))
        .and_then(Value::as_str)
        .map(str::to_string)
}

pub(crate) fn parse_tile(t: &Value) -> Option<VideoItem> {
    if is_ad(t) {
        return None;
    }
    if let Some(cmd) = t.get("onSelectCommand")
        && is_promo_or_non_watch_command(cmd)
    {
        return None;
    }
    let ctype = t.get("contentType").and_then(Value::as_str).unwrap_or("");
    if !ctype.is_empty() && ctype != "TILE_CONTENT_TYPE_VIDEO" {
        return None;
    }
    if ctype.is_empty() && t.pointer("/onSelectCommand/watchEndpoint/videoId").is_none() {
        return None;
    }
    let id = t
        .get("contentId")
        .and_then(Value::as_str)
        .or_else(|| {
            t.pointer("/onSelectCommand/watchEndpoint/videoId")
                .and_then(Value::as_str)
        })?
        .to_string();
    if !is_valid_video_id(&id) {
        return None;
    }
    let meta = t.pointer("/metadata/tileMetadataRenderer")?;
    let title = meta.get("title").map(text).unwrap_or_default();
    let thumbnail = t
        .pointer("/header/tileHeaderRenderer/thumbnail")
        .and_then(best_thumb)
        .unwrap_or_else(|| default_thumb(&id));
    let mut overlays = Vec::new();
    find_all(t, "thumbnailOverlayTimeStatusRenderer", &mut overlays);
    let badge = overlays.first().and_then(|o| o.get("text")).map(text);
    let is_live = overlays
        .iter()
        .any(|o| o.get("style").and_then(Value::as_str) == Some("LIVE"));
    let mut parts: Vec<String> = Vec::new();
    let mut channel_id = None;
    for line in meta
        .get("lines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for item in line
            .pointer("/lineRenderer/items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let r = item.get("lineItemRenderer").unwrap_or(item);
            let tx = r.get("text").map(text).unwrap_or_default();
            if channel_id.is_none() {
                channel_id = find(r, "browseEndpoint")
                    .and_then(|b| b.get("browseId"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            let tx = tx.trim().trim_matches('•').trim().to_string();
            if !tx.is_empty() {
                parts.push(tx);
            }
        }
    }
    if channel_id.is_none() {
        let mut eps = Vec::new();
        find_all(t, "browseEndpoint", &mut eps);
        channel_id = eps
            .iter()
            .filter_map(|b| b.get("browseId").and_then(Value::as_str))
            .find(|b| b.starts_with("UC"))
            .map(str::to_string);
    }
    let published = parts
        .iter()
        .find(|p| p.to_lowercase().contains("ago") || p.to_lowercase().contains("streamed"))
        .or_else(|| parts.iter().find(|p| parse_relative_time(p).is_some()))
        .cloned();
    let views = parts
        .iter()
        .find(|p| p.to_lowercase().contains("view") || p.to_lowercase().contains("watching"))
        .or_else(|| {
            parts
                .iter()
                .skip(1)
                .find(|p| Some(*p) != published.as_ref() && p.chars().next().is_some_and(|c| c.is_ascii_digit()))
        })
        .cloned();
    let channel_name = parts
        .iter()
        .find(|p| Some(*p) != views.as_ref() && Some(*p) != published.as_ref())
        .cloned()
        .unwrap_or_default();
    let duration_secs = badge.as_deref().and_then(parse_duration);
    Some(VideoItem {
        id,
        title,
        thumbnail,
        channel_name,
        channel_id,
        duration_text: badge.filter(|_| duration_secs.is_some()),
        duration_secs,
        views_text: views,
        published_text: published,
        is_live,
        watched_percent: extract_watched_percent(t),
        ..Default::default()
    })
}

fn is_verified_badge_renderer(b: &Value) -> bool {
    let mbr = b.get("metadataBadgeRenderer").unwrap_or(b);
    let style = mbr
        .get("style")
        .or_else(|| mbr.get("badgeStyle"))
        .and_then(Value::as_str);
    if matches!(
        style,
        Some("BADGE_STYLE_TYPE_VERIFIED" | "BADGE_STYLE_TYPE_VERIFIED_ARTIST")
    ) {
        return true;
    }
    let icon = mbr.pointer("/icon/iconType").and_then(Value::as_str);
    if matches!(
        icon,
        Some("CHECK_CIRCLE_THICK" | "CHECK_CIRCLE_FILLED" | "OFFICIAL_ARTIST_BADGE")
    ) {
        return true;
    }
    let tooltip = mbr
        .get("tooltip")
        .or_else(|| mbr.pointer("/accessibilityData/label"))
        .and_then(Value::as_str)
        .map(str::trim);
    tooltip.is_some_and(|t| {
        t.eq_ignore_ascii_case("verified")
            || t.eq_ignore_ascii_case("official artist channel")
    })
}

fn has_verified_badge(v: &Value) -> bool {
    for key in ["ownerBadges", "badges"] {
        if let Some(arr) = v.get(key).and_then(Value::as_array)
            && arr.iter().any(is_verified_badge_renderer)
        {
            return true;
        }
    }
    false
}

fn part_has_verified_badge(part: &Value) -> bool {
    if let Some(runs) = part.pointer("/text/attachmentRuns").and_then(Value::as_array) {
        let mut imgs = Vec::new();
        for run in runs {
            find_all(run, "clientResource", &mut imgs);
        }
        if imgs.iter().any(|cr| {
            matches!(
                cr.get("imageName").and_then(Value::as_str),
                Some(
                    "CHECK_CIRCLE_FILLED"
                        | "CHECK_CIRCLE_THICK"
                        | "OFFICIAL_ARTIST_BADGE"
                        | "AUDIO_BADGE"
                )
            )
        }) {
            return true;
        }
    }
    let mut badges = Vec::new();
    find_all(part, "metadataBadgeRenderer", &mut badges);
    badges.into_iter().any(is_verified_badge_renderer)
}

fn extract_preview_thumb(v: &Value) -> Option<String> {
    v.pointer("/richThumbnail/movingThumbnailRenderer/movingThumbnailDetails/thumbnails/0/url")
        .or_else(|| {
            find(v, "movingThumbnailRenderer")
                .and_then(|m| m.pointer("/movingThumbnailDetails/thumbnails/0/url"))
        })
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(fix_url)
}

fn parse_watched_percent_value(v: &Value) -> Option<u8> {
    let n = v.as_f64()?;
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    Some(n.round().min(100.0) as u8)
}

fn extract_watched_percent(v: &Value) -> Option<u8> {
    if let Some(overlays) = v.get("thumbnailOverlays").and_then(Value::as_array) {
        for o in overlays {
            if let Some(p) = o
                .pointer("/thumbnailOverlayResumePlaybackRenderer/percentDurationWatched")
                .or_else(|| {
                    o.pointer("/thumbnailOverlayProgressBarRenderer/percentDurationWatched")
                })
                .and_then(parse_watched_percent_value)
            {
                return Some(p);
            }
        }
    }
    let mut resume = Vec::new();
    find_all(v, "thumbnailOverlayResumePlaybackRenderer", &mut resume);
    if let Some(p) = resume
        .into_iter()
        .filter_map(|r| r.get("percentDurationWatched"))
        .find_map(parse_watched_percent_value)
    {
        return Some(p);
    }
    let mut bars = Vec::new();
    find_all(v, "thumbnailOverlayProgressBarViewModel", &mut bars);
    bars.into_iter()
        .filter_map(|b| b.get("startPercent"))
        .find_map(parse_watched_percent_value)
}

fn value_has_live_marker(v: &Value) -> bool {
    match v {
        Value::String(s) => s == "LIVE" || s.contains("LIVE_NOW"),
        Value::Object(m) => m
            .iter()
            .any(|(k, c)| k == "LIVE" || k.contains("LIVE_NOW") || value_has_live_marker(c)),
        Value::Array(a) => a.iter().any(value_has_live_marker),
        _ => false,
    }
}

fn has_live_badge(r: &Value) -> bool {
    r.get("badges").is_some_and(value_has_live_marker)
}

fn parse_video_renderer(r: &Value) -> Option<VideoItem> {
    if is_ad(r) || r.get("navigationEndpoint").is_some_and(is_promo_or_non_watch_command) {
        return None;
    }
    let id = r.get("videoId")?.as_str()?.to_string();
    if !is_valid_video_id(&id) {
        return None;
    }
    let title = opt_text(r.get("title"))
        .or_else(|| opt_text(r.get("headline")))
        .unwrap_or_default();
    let owner = r
        .get("ownerText")
        .or_else(|| r.get("longBylineText"))
        .or_else(|| r.get("shortBylineText"));
    let channel_name = owner.map(text).unwrap_or_default();
    let channel_id = owner
        .and_then(|o| o.pointer("/runs/0/navigationEndpoint/browseEndpoint/browseId"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut duration_text = opt_text(r.get("lengthText"));
    if duration_text.is_none() {
        let mut ov = Vec::new();
        find_all(r, "thumbnailOverlayTimeStatusRenderer", &mut ov);
        duration_text = ov.first().and_then(|o| opt_text(o.get("text")));
    }
    let is_live = has_live_badge(r)
        || duration_text
            .as_deref()
            .is_some_and(|d| d.eq_ignore_ascii_case("live"));
    let is_upcoming = r.get("upcomingEventData").is_some();
    let is_verified = has_verified_badge(r);
    let duration_secs = duration_text.as_deref().and_then(parse_duration);
    let published_text = opt_text(r.get("publishedTimeText"));
    let views_text =
        opt_text(r.get("shortViewCountText")).or_else(|| opt_text(r.get("viewCountText")));
    let snippet = r
        .pointer("/detailedMetadataSnippets/0/snippetText")
        .map(text)
        .or_else(|| opt_text(r.get("descriptionSnippet")));
    let avatar = r
        .pointer("/channelThumbnailSupportedRenderers/channelThumbnailWithLinkRenderer/thumbnail")
        .or_else(|| r.get("channelThumbnail"))
        .and_then(small_thumb);
    let is_short = r.pointer("/navigationEndpoint/reelWatchEndpoint").is_some();
    let set_video_id = s(r, "/setVideoId");
    let preview_thumb = extract_preview_thumb(r);
    let watched_percent = extract_watched_percent(r);
    Some(VideoItem {
        thumbnail: r
            .get("thumbnail")
            .and_then(best_thumb)
            .unwrap_or_else(|| default_thumb(&id)),
        published_ts: published_text.as_deref().and_then(parse_relative_time),
        id,
        title,
        channel_name,
        channel_id,
        channel_avatar: avatar,
        duration_text: if is_live { None } else { duration_text },
        duration_secs,
        views_text,
        published_text,
        description_snippet: snippet.filter(|s| !s.is_empty()),
        is_live,
        is_short,
        is_upcoming,
        set_video_id,
        is_verified,
        preview_thumb,
        watched_percent,
    })
}

fn parse_video_card(r: &Value) -> Option<VideoItem> {
    if is_ad(r) || r.get("navigationEndpoint").is_some_and(is_promo_or_non_watch_command) {
        return None;
    }
    let id = r
        .get("videoId")
        .and_then(Value::as_str)
        .or_else(|| {
            r.pointer("/navigationEndpoint/watchEndpoint/videoId")
                .and_then(Value::as_str)
        })?
        .to_string();
    if !is_valid_video_id(&id) {
        return None;
    }
    let title = opt_text(r.get("title"))
        .or_else(|| opt_text(r.get("headline")))
        .unwrap_or_default();
    let owner = r
        .get("bylineText")
        .or_else(|| r.get("ownerText"))
        .or_else(|| r.get("longBylineText"))
        .or_else(|| r.get("shortBylineText"));
    let channel_name = owner.map(text).unwrap_or_default();
    let channel_id = owner
        .and_then(|o| find(o, "browseEndpoint"))
        .and_then(|b| b.get("browseId"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut duration_text = opt_text(r.get("lengthText"));
    if duration_text.is_none() {
        let mut ov = Vec::new();
        find_all(r, "thumbnailOverlayTimeStatusRenderer", &mut ov);
        duration_text = ov.first().and_then(|o| opt_text(o.get("text")));
    }
    let is_live = has_live_badge(r)
        || duration_text
            .as_deref()
            .is_some_and(|d| d.eq_ignore_ascii_case("live"));
    let is_upcoming = r.get("upcomingEventData").is_some();
    let duration_secs = duration_text.as_deref().and_then(parse_duration);

    let mut views_text =
        opt_text(r.get("shortViewCountText")).or_else(|| opt_text(r.get("viewCountText")));
    let mut published_text = opt_text(r.get("publishedTimeText"));

    if views_text.is_none() || published_text.is_none() {
        let meta_raw = opt_text(r.get("metadataDetails"))
            .or_else(|| opt_text(r.get("metadataText")))
            .or_else(|| opt_text(r.get("videoInfo")));
        if let Some(meta) = meta_raw {
            let parts: Vec<String> = meta
                .split(['·', '•'])
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            for part in &parts {
                if published_text.is_none() && parse_relative_time(part).is_some() {
                    published_text = Some(part.clone());
                } else if views_text.is_none() {
                    views_text = Some(part.clone());
                } else if published_text.is_none() {
                    published_text = Some(part.clone());
                }
            }
        }
    }

    let avatar = r
        .pointer("/channelThumbnailSupportedRenderers/channelThumbnailWithLinkRenderer/thumbnail")
        .or_else(|| r.get("channelThumbnail"))
        .or_else(|| r.get("avatar"))
        .and_then(small_thumb);
    let thumbnail = r
        .get("thumbnail")
        .or_else(|| r.get("thumbnails"))
        .and_then(best_thumb)
        .unwrap_or_else(|| default_thumb(&id));
    let is_short = r.pointer("/navigationEndpoint/reelWatchEndpoint").is_some();
    let is_verified = has_verified_badge(r);
    let preview_thumb = extract_preview_thumb(r);
    let watched_percent = extract_watched_percent(r);

    Some(VideoItem {
        published_ts: published_text.as_deref().and_then(parse_relative_time),
        id,
        title,
        channel_name,
        channel_id,
        channel_avatar: avatar,
        thumbnail,
        duration_text: if is_live { None } else { duration_text },
        duration_secs,
        views_text,
        published_text,
        is_live,
        is_short,
        is_upcoming,
        is_verified,
        preview_thumb,
        watched_percent,
        ..Default::default()
    })
}

fn parse_post_renderer(r: &Value) -> Option<PostItem> {
    let id = r
        .get("postId")
        .or_else(|| r.get("id"))
        .and_then(Value::as_str)?
        .to_string();
    let orig = r.pointer("/originalPost/backstagePostRenderer");
    let author = opt_text(r.get("authorText"))
        .or_else(|| opt_text(r.get("displayName")))
        .or_else(|| orig.and_then(|o| opt_text(o.get("authorText"))))
        .unwrap_or_default();
    let author_id = r
        .pointer("/authorEndpoint/browseEndpoint/browseId")
        .or_else(|| r.pointer("/authorText/runs/0/navigationEndpoint/browseEndpoint/browseId"))
        .or_else(|| orig.and_then(|o| o.pointer("/authorEndpoint/browseEndpoint/browseId")))
        .and_then(Value::as_str)
        .map(str::to_string);
    let author_avatar = r
        .get("authorThumbnail")
        .or_else(|| r.get("thumbnail"))
        .or_else(|| orig.and_then(|o| o.get("authorThumbnail")))
        .and_then(small_thumb);
    let published_text = opt_text(r.get("publishedTimeText"))
        .or_else(|| orig.and_then(|o| opt_text(o.get("publishedTimeText"))));
    let content = opt_text(r.get("contentText"))
        .or_else(|| opt_text(r.get("content")))
        .or_else(|| orig.and_then(|o| opt_text(o.get("contentText"))))
        .unwrap_or_default();

    let att = r
        .get("backstageAttachment")
        .or_else(|| orig.and_then(|o| o.get("backstageAttachment")));
    let mut images = Vec::new();
    let mut poll_choices = Vec::new();
    let mut poll_options = Vec::new();
    let mut poll_total_votes = None;
    let mut attached_video = None;
    let mut attached_playlist = None;

    if let Some(att) = att {
        if let Some(arr) = att
            .pointer("/postMultiImageRenderer/images")
            .and_then(Value::as_array)
        {
            for img in arr {
                if let Some(url) = img
                    .pointer("/backstageImageRenderer/image")
                    .or_else(|| img.get("image"))
                    .and_then(best_thumb)
                {
                    images.push(url);
                }
            }
        } else if let Some(url) = att
            .pointer("/backstageImageRenderer/image")
            .or_else(|| att.get("image"))
            .and_then(best_thumb)
        {
            images.push(url);
        }

        if let Some(poll) = att.get("pollRenderer") {
            poll_total_votes = opt_text(poll.get("totalVotes"));
            if let Some(choices) = poll.get("choices").and_then(Value::as_array) {
                let any_selected = choices.iter().any(|ch| {
                    ch.get("selected").and_then(Value::as_bool) == Some(true)
                        || ch.get("voteStatus").and_then(Value::as_str) == Some("SELECTED")
                });
                for ch in choices {
                    let Some(tx) = opt_text(ch.get("text")) else {
                        continue;
                    };
                    let selected = ch.get("selected").and_then(Value::as_bool) == Some(true)
                        || ch.get("voteStatus").and_then(Value::as_str) == Some("SELECTED");
                    let vote_ratio = if selected {
                        ch.get("voteRatioIfSelected")
                            .or_else(|| ch.get("voteRatio"))
                    } else if any_selected {
                        ch.get("voteRatioIfNotSelected")
                            .or_else(|| ch.get("voteRatio"))
                    } else {
                        ch.get("voteRatio")
                            .or_else(|| ch.get("voteRatioIfNotSelected"))
                    }
                    .and_then(Value::as_f64);
                    let votes_text = if selected {
                        opt_text(ch.get("votePercentageIfSelected"))
                            .or_else(|| opt_text(ch.get("votePercentage")))
                    } else if any_selected {
                        opt_text(ch.get("votePercentageIfNotSelected"))
                            .or_else(|| opt_text(ch.get("votePercentage")))
                    } else {
                        opt_text(ch.get("votePercentage"))
                            .or_else(|| opt_text(ch.get("votePercentageIfNotSelected")))
                    };
                    let action_of = |key: &str| {
                        ch.get(key)
                            .and_then(|ep| find(ep, "performCommentActionEndpoint"))
                            .and_then(|p| p.get("action"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    };
                    let vote_params = if selected {
                        action_of("deselectServiceEndpoint")
                            .or_else(|| action_of("selectServiceEndpoint"))
                    } else {
                        action_of("selectServiceEndpoint")
                            .or_else(|| action_of("deselectServiceEndpoint"))
                    };
                    poll_options.push(tx.clone());
                    poll_choices.push(PostPollChoice {
                        text: tx,
                        vote_ratio,
                        votes_text,
                        selected,
                        vote_params,
                    });
                }
            }
        }

        attached_video = att
            .get("videoRenderer")
            .or_else(|| att.get("compactVideoRenderer"))
            .and_then(parse_video_renderer)
            .map(Box::new);

        attached_playlist = att
            .get("playlistRenderer")
            .or_else(|| att.get("compactPlaylistRenderer"))
            .and_then(parse_playlist_renderer)
            .map(Box::new);
    }

    let likes_text = opt_text(r.get("voteCount"))
        .or_else(|| orig.and_then(|o| opt_text(o.get("voteCount"))));
    let cab = r
        .pointer("/actionButtons/commentActionButtonsRenderer")
        .or_else(|| orig.and_then(|o| o.pointer("/actionButtons/commentActionButtonsRenderer")));
    let comments_text = cab
        .and_then(|c| {
            opt_text(c.pointer("/replyButton/buttonRenderer/text"))
                .or_else(|| opt_text(c.pointer("/replyButton/buttonRenderer/replyCount")))
                .or_else(|| opt_text(c.get("replyCount")))
        });

    let like_tb = cab
        .and_then(|c| c.get("likeButton"))
        .map(|lb| lb.get("toggleButtonRenderer").unwrap_or(lb));
    let is_liked = like_tb
        .and_then(|tb| tb.get("isToggled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let extract_like_tok = |ep_keys: &[&str]| -> Option<String> {
        let tb = like_tb?;
        for k in ep_keys {
            if let Some(tok) = tb
                .get(*k)
                .and_then(|ep| find(ep, "performCommentActionEndpoint"))
                .and_then(|p| p.get("action"))
                .and_then(Value::as_str)
            {
                return Some(tok.to_string());
            }
        }
        None
    };
    let like_token = extract_like_tok(&["defaultServiceEndpoint", "defaultNavigationEndpoint"]);
    let unlike_token = extract_like_tok(&["toggledServiceEndpoint", "toggledNavigationEndpoint"]);

    let comments_token = cab
        .and_then(|c| c.get("replyButton"))
        .and_then(|rb| extract_post_comments_token(rb, &id, author_id.as_deref()));

    Some(PostItem {
        id,
        author,
        author_id,
        author_avatar,
        published_text,
        content,
        images,
        likes_text,
        comments_text,
        poll_choices,
        poll_options,
        poll_total_votes,
        attached_video,
        attached_playlist,
        like_token,
        unlike_token,
        comments_token,
        is_liked,
    })
}

fn parse_reel_item(r: &Value) -> Option<VideoItem> {
    if is_ad(r) || r.get("navigationEndpoint").is_some_and(is_promo_or_non_watch_command) {
        return None;
    }
    let id = r.get("videoId")?.as_str()?.to_string();
    if !is_valid_video_id(&id) {
        return None;
    }
    Some(VideoItem {
        title: opt_text(r.get("headline")).unwrap_or_default(),
        thumbnail: format!("https://i.ytimg.com/vi/{id}/oar2.jpg"),
        views_text: opt_text(r.get("viewCountText")),
        id,
        is_short: true,
        ..Default::default()
    })
}

fn parse_shorts_lockup(r: &Value) -> Option<VideoItem> {
    if is_ad(r) || r.get("onTap").is_some_and(is_promo_or_non_watch_command) {
        return None;
    }
    let id = r
        .pointer("/onTap/innertubeCommand/reelWatchEndpoint/videoId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            r.get("entityId")
                .and_then(Value::as_str)
                .map(|e| e.trim_start_matches("shorts-shelf-item-").to_string())
        })?;
    if !is_valid_video_id(&id) {
        return None;
    }
    let title = r
        .pointer("/overlayMetadata/primaryText/content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let views = s(r, "/overlayMetadata/secondaryText/content");
    Some(VideoItem {
        thumbnail: r
            .pointer("/thumbnail")
            .and_then(best_thumb)
            .unwrap_or_else(|| format!("https://i.ytimg.com/vi/{id}/oar2.jpg")),
        id,
        title,
        views_text: views,
        is_short: true,
        ..Default::default()
    })
}

fn parse_lockup(l: &Value) -> Option<Item> {
    if is_ad(l) {
        return None;
    }
    if let Some(tap) = l
        .pointer("/rendererContext/commandContext/onTap")
        .or_else(|| l.get("onTap"))
        && is_promo_or_non_watch_command(tap)
    {
        return None;
    }
    let id = l.get("contentId")?.as_str()?.to_string();
    let ctype = l.get("contentType").and_then(Value::as_str).unwrap_or("");
    let meta = l.pointer("/metadata/lockupMetadataViewModel")?;
    let title = meta
        .pointer("/title/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let thumb_vm = l.pointer("/contentImage/thumbnailViewModel").or_else(|| {
        l.pointer("/contentImage/collectionThumbnailViewModel/primaryThumbnail/thumbnailViewModel")
    });
    let thumbnail = thumb_vm.and_then(|t| t.get("image")).and_then(best_thumb);
    let mut badge_texts = Vec::new();
    if let Some(t) = thumb_vm {
        let mut found = Vec::new();
        find_all(t, "thumbnailBadgeViewModel", &mut found);
        for b in found {
            if let Some(tx) = b.get("text").and_then(Value::as_str) {
                badge_texts.push(tx.to_string());
            }
        }
    }
    let mut channel_name = None;
    let mut channel_id = None;
    let mut views = None;
    let mut published = None;
    let mut others = Vec::new();
    let mut is_verified = has_verified_badge(l) || has_verified_badge(meta);
    if let Some(rows) = meta
        .pointer("/metadata/contentMetadataViewModel/metadataRows")
        .and_then(Value::as_array)
    {
        for row in rows {
            for part in row
                .get("metadataParts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if part_has_verified_badge(part) {
                    is_verified = true;
                }
                let Some(tx) = part.pointer("/text/content").and_then(Value::as_str) else {
                    continue;
                };
                let tx = tx.trim().to_string();
                if tx.is_empty() {
                    continue;
                }
                let browse = find(part, "browseEndpoint")
                    .and_then(|b| b.get("browseId"))
                    .and_then(Value::as_str);
                let low = tx.to_lowercase();
                if let Some(b) = browse.filter(|b| b.starts_with("UC")) {
                    channel_name = Some(tx);
                    channel_id = Some(b.to_string());
                } else if low.contains("view") || low.contains("watching") || low.contains("waiting") {
                    views = Some(tx);
                } else if low.contains("ago")
                    || low.contains("streamed")
                    || low.contains("premiere")
                    || low.contains("scheduled")
                {
                    published = Some(tx);
                } else {
                    others.push(tx);
                }
            }
        }
    }
    if channel_id.is_none() {
        channel_id = meta
            .pointer("/image/decoratedAvatarViewModel/rendererContext/commandContext/onTap/innertubeCommand/browseEndpoint/browseId")
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    let avatar = meta
        .pointer("/image/decoratedAvatarViewModel/avatar/avatarViewModel/image")
        .and_then(small_thumb);
    if channel_id.is_none() {
        let mut eps = Vec::new();
        find_all(l, "browseEndpoint", &mut eps);
        channel_id = eps
            .iter()
            .filter_map(|b| b.get("browseId").and_then(Value::as_str))
            .find(|b| b.starts_with("UC"))
            .map(str::to_string);
    }
    if channel_name.is_none() {
        channel_name = others.first().cloned();
    }

    match ctype {
        "LOCKUP_CONTENT_TYPE_VIDEO"
        | "LOCKUP_CONTENT_TYPE_MUSIC"
        | "LOCKUP_CONTENT_TYPE_SHORT" => {
            if !is_valid_video_id(&id) {
                return None;
            }
            let is_short = ctype == "LOCKUP_CONTENT_TYPE_SHORT";
            let is_live = badge_texts.iter().any(|b| b.eq_ignore_ascii_case("live"));
            let is_upcoming = badge_texts
                .iter()
                .any(|b| b.eq_ignore_ascii_case("upcoming"));
            let duration_text = badge_texts
                .iter()
                .find(|b| parse_duration(b).is_some())
                .cloned();
            let published = published.or_else(|| {
                others
                    .iter()
                    .find(|o| parse_relative_time(o).is_some())
                    .cloned()
            });
            let views = views.or_else(|| {
                others
                    .iter()
                    .filter(|o| Some(*o) != published.as_ref() && Some(*o) != channel_name.as_ref())
                    .find(|o| o.chars().any(|c| c.is_ascii_digit()))
                    .cloned()
            });
            let published = published.or_else(|| {
                others
                    .iter()
                    .find(|o| {
                        Some(*o) != views.as_ref()
                            && Some(*o) != channel_name.as_ref()
                            && o.chars().any(|c| c.is_ascii_digit())
                    })
                    .cloned()
            });
            let views = views.map(|v| {
                if v.chars()
                    .all(|c| c.is_ascii_digit() || c == '.' || c == ',' || "KMB".contains(c))
                {
                    format!("{v} views")
                } else {
                    v
                }
            });
            let preview_thumb = extract_preview_thumb(l);
            let watched_percent = extract_watched_percent(l);
            Some(Item::Video(VideoItem {
                thumbnail: thumbnail.unwrap_or_else(|| default_thumb(&id)),
                duration_secs: duration_text.as_deref().and_then(parse_duration),
                duration_text,
                published_ts: published.as_deref().and_then(parse_relative_time),
                published_text: published,
                views_text: views,
                channel_name: channel_name.unwrap_or_default(),
                channel_id,
                channel_avatar: avatar,
                title,
                id,
                is_live,
                is_upcoming,
                is_short,
                is_verified,
                preview_thumb,
                watched_percent,
                ..Default::default()
            }))
        }
        "LOCKUP_CONTENT_TYPE_PLAYLIST"
        | "LOCKUP_CONTENT_TYPE_PODCAST"
        | "LOCKUP_CONTENT_TYPE_ALBUM"
        | "LOCKUP_CONTENT_TYPE_COURSE"
        | "LOCKUP_CONTENT_TYPE_SHOW" => {
            let watch_ep = find(l, "watchEndpoint");
            let ep_playlist_id = watch_ep
                .and_then(|w| w.get("playlistId"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let browse_pl_id = find(l, "browseEndpoint")
                .and_then(|b| b.get("browseId"))
                .and_then(Value::as_str)
                .map(str::trim)
                .and_then(|bid| bid.strip_prefix("VL"))
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let normalized_content_id = id
                .trim()
                .strip_prefix("VL")
                .filter(|s| !s.is_empty())
                .unwrap_or(id.trim())
                .to_string();
            if is_promo_browse_id(&id) {
                return None;
            }
            let resolved_id = ep_playlist_id
                .or(browse_pl_id)
                .unwrap_or(normalized_content_id);
            if !is_valid_playlist_id(&resolved_id) {
                return None;
            }
            let first_video_id = watch_ep
                .and_then(|w| w.get("videoId"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| is_valid_video_id(s))
                .map(str::to_string)
                .or_else(|| {
                    (resolved_id.starts_with("RD") && is_valid_video_id(&id) && id != resolved_id)
                        .then_some(id)
                });
            Some(Item::Playlist(PlaylistItem {
                id: resolved_id,
                title,
                thumbnail,
                channel_name,
                channel_id,
                video_count_text: badge_texts.first().cloned(),
                first_video_id,
            }))
        }
        "LOCKUP_CONTENT_TYPE_CHANNEL" => {
            let resolved_id = id.trim();
            if !is_valid_channel_id(resolved_id) {
                return None;
            }
            Some(Item::Channel(ChannelItem {
                id: resolved_id.to_string(),
                name: title,
                avatar: thumbnail,
                is_verified,
                ..Default::default()
            }))
        }
        _ => None,
    }
}

fn is_valid_playlist_id(id: &str) -> bool {
    let id = id.trim();
    if id.len() < 2 || id.len() > 128 || is_promo_browse_id(id) {
        return false;
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return false;
    }
    matches!(id, "WL" | "LL" | "LM")
        || id.starts_with("PL")
        || id.starts_with("RD")
        || id.starts_with("OLAK5uy_")
        || id.starts_with("UU")
        || id.starts_with("FL")
        || id.starts_with("EL")
        || id.starts_with("EC")
        || id.starts_with("PU")
        || id.starts_with("TL")
        || id.starts_with("MPREb_")
}

fn is_valid_channel_id(id: &str) -> bool {
    let id = id.trim();
    if id.is_empty() || is_promo_browse_id(id) {
        return false;
    }
    if id.starts_with("UC") {
        return id.len() >= 4
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    }
    if let Some(handle) = id.strip_prefix('@') {
        return !handle.is_empty()
            && handle.len() <= 64
            && handle
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    }
    false
}

fn parse_channel_renderer(r: &Value) -> Option<ChannelItem> {
    if is_ad(r) {
        return None;
    }
    let id = r.get("channelId")?.as_str()?.to_string();
    let a = opt_text(r.get("subscriberCountText"));
    let b = opt_text(r.get("videoCountText"));
    let (handle, subs) = match (&a, &b) {
        (Some(x), y) if x.starts_with('@') => (Some(x.clone()), y.clone()),
        _ => (None, a.clone()),
    };
    Some(ChannelItem {
        id,
        name: opt_text(r.get("title")).unwrap_or_default(),
        avatar: r.get("thumbnail").and_then(best_thumb),
        handle,
        subscribers_text: subs,
        video_count_text: if a.as_deref().map(|x| x.starts_with('@')).unwrap_or(false) {
            None
        } else {
            b
        },
        description: opt_text(r.get("descriptionSnippet")),
        is_verified: has_verified_badge(r),
    })
}

fn parse_playlist_renderer(r: &Value) -> Option<PlaylistItem> {
    if is_ad(r) {
        return None;
    }
    let id = r.get("playlistId")?.as_str()?.to_string();
    let thumbnail = r
        .pointer("/thumbnails/0")
        .and_then(best_thumb)
        .or_else(|| r.get("thumbnail").and_then(best_thumb))
        .or_else(|| {
            r.pointer("/thumbnailRenderer/playlistVideoThumbnailRenderer/thumbnail")
                .and_then(best_thumb)
        });
    let owner = r
        .get("longBylineText")
        .or_else(|| r.get("shortBylineText"));
    Some(PlaylistItem {
        id,
        title: opt_text(r.get("title")).unwrap_or_default(),
        thumbnail,
        channel_name: owner.map(text),
        channel_id: owner
            .and_then(|o| o.pointer("/runs/0/navigationEndpoint/browseEndpoint/browseId"))
            .and_then(Value::as_str)
            .map(str::to_string),
        video_count_text: opt_text(r.get("videoCountText"))
            .or_else(|| opt_text(r.get("videoCountShortText")))
            .or_else(|| {
                r.get("videoCount")
                    .and_then(Value::as_str)
                    .map(|c| format!("{c} videos"))
            }),
        first_video_id: r
            .pointer("/navigationEndpoint/watchEndpoint/videoId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| is_valid_video_id(s))
            .map(str::to_string),
    })
}

fn parse_suggestions_jsonp(t: &str) -> Option<Vec<String>> {
    let start = t.find('(')? + 1;
    let end = t.rfind(')')?;
    let v: Value = serde_json::from_str(t.get(start..end)?).ok()?;
    Some(
        v.get(1)?
            .as_array()?
            .iter()
            .filter_map(|e| {
                e.get(0)
                    .and_then(Value::as_str)
                    .or_else(|| e.as_str())
                    .map(str::to_string)
            })
            .collect(),
    )
}

fn parse_like_status_str(s: &str) -> i8 {
    match s {
        "LIKE" => 1,
        "DISLIKE" => -1,
        _ => 0,
    }
}

fn find_like_status_mutation<'a>(r: &'a Value, key: &str) -> Option<&'a str> {
    let muts = r
        .pointer("/frameworkUpdates/entityBatchUpdate/mutations")
        .and_then(Value::as_array)?;
    for m in muts {
        if m.get("entityKey").and_then(Value::as_str) == Some(key)
            && let Some(st) = m
                .pointer("/payload/likeStatusEntityPayload/likeStatus")
                .or_else(|| m.pointer("/payload/likeStatusEntity/likeStatus"))
                .and_then(Value::as_str)
        {
            return Some(st);
        }
    }
    None
}

fn parse_watch_next(video_id: &str, r: &Value) -> WatchInfo {
    let mut w = WatchInfo {
        id: video_id.to_string(),
        ..Default::default()
    };
    let results = r
        .pointer("/contents/twoColumnWatchNextResults")
        .cloned()
        .unwrap_or(Value::Null);
    if let Some(p) = find(&results, "videoPrimaryInfoRenderer") {
        w.title = opt_text(p.get("title")).unwrap_or_default();
        w.views_text = p
            .pointer("/viewCount/videoViewCountRenderer/viewCount")
            .map(text)
            .unwrap_or_default();
        w.date_text = opt_text(p.get("dateText")).unwrap_or_default();
        w.is_live = p
            .pointer("/viewCount/videoViewCountRenderer/isLive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if let Some(like) = find(p, "likeButtonViewModel") {
            let like = like.get("likeButtonViewModel").unwrap_or(like);
            w.likes_text = find(like, "defaultButtonViewModel")
                .and_then(|b| b.pointer("/buttonViewModel/title"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let mut status = like
                .get("likeStatusEntityKey")
                .and_then(Value::as_str)
                .and_then(|key| find_like_status_mutation(r, key))
                .or_else(|| {
                    like.pointer("/likeStatusEntity/likeStatus")
                        .and_then(Value::as_str)
                })
                .map(parse_like_status_str)
                .unwrap_or(0);
            if status == 0 {
                let is_toggled = |v: &Value| -> bool {
                    v.get("toggleButtonViewModel")
                        .and_then(|tb| {
                            tb.get("toggleButtonViewModel")
                                .unwrap_or(tb)
                                .get("isToggled")
                        })
                        .and_then(Value::as_bool)
                        == Some(true)
                };
                if is_toggled(like) {
                    status = 1;
                } else if find(p, "dislikeButtonViewModel")
                    .map(|d| d.get("dislikeButtonViewModel").unwrap_or(d))
                    .is_some_and(is_toggled)
                {
                    status = -1;
                }
            }
            w.like_status = status;
        } else if let Some(like) = find(p, "likeButtonRenderer") {
            w.like_status = like
                .get("likeStatus")
                .and_then(Value::as_str)
                .map(parse_like_status_str)
                .unwrap_or(0);
        }
    }
    if let Some(sec) = find(&results, "videoSecondaryInfoRenderer") {
        w.is_subscribed = find(sec, "subscribeButtonViewModel")
            .map(|sb| sb.get("subscribeButtonViewModel").unwrap_or(sb))
            .and_then(|sb| sb.pointer("/subscribeButtonContent/subscribeState/subscribed"))
            .and_then(Value::as_bool)
            .or_else(|| {
                find(sec, "subscribeButtonRenderer")
                    .and_then(|sb| sb.get("subscribed"))
                    .and_then(Value::as_bool)
            })
            .unwrap_or(false);
        let (pref, all_p, pers_p, none_p) = parse_notification_preference(sec);
        w.notification_pref = pref;
        w.notification_pref_all_params = all_p;
        w.notification_pref_personalized_params = pers_p;
        w.notification_pref_none_params = none_p;
        if let Some(o) = sec.pointer("/owner/videoOwnerRenderer") {
            w.channel.name = opt_text(o.get("title")).unwrap_or_default();
            w.channel.id = o
                .pointer("/navigationEndpoint/browseEndpoint/browseId")
                .or_else(|| o.pointer("/title/runs/0/navigationEndpoint/browseEndpoint/browseId"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            w.channel.avatar = o.get("thumbnail").and_then(best_thumb);
            w.channel.subscribers_text = opt_text(o.get("subscriberCountText"));
            if w.channel.name.is_empty()
                && let Some(t) = o.pointer("/attributedTitle/content").and_then(Value::as_str)
            {
                w.channel.name = t.to_string();
            }
            if w.channel.id.is_empty() || w.channel.avatar.is_none() {
                let mut list = Vec::new();
                find_all(o, "listItemViewModel", &mut list);
                if let Some(first) = list.first() {
                    if w.channel.id.is_empty() {
                        w.channel.id = find(first, "browseEndpoint")
                            .and_then(|b| b.get("browseId"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                    }
                    if w.channel.subscribers_text.is_none() {
                        w.channel.subscribers_text = first
                            .pointer("/subtitle/content")
                            .and_then(Value::as_str)
                            .and_then(|s| s.split('\u{2022}').nth(1))
                            .map(|s| {
                                s.chars()
                                    .filter(|c| !('\u{2066}'..='\u{2069}').contains(c) && *c != '\u{200e}')
                                    .collect::<String>()
                                    .trim()
                                    .to_string()
                            })
                            .filter(|s| !s.is_empty());
                    }
                }
                if w.channel.avatar.is_none() {
                    w.channel.avatar = o
                        .pointer("/avatarStack/avatarStackViewModel/avatars/0/avatarViewModel/image/sources/0/url")
                        .and_then(Value::as_str)
                        .map(fix_url);
                }
            }
        }
        w.description = sec
            .pointer("/attributedDescription/content")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| opt_text(sec.get("description")))
            .unwrap_or_default();
    }

    if let Some(sr) = results.pointer("/secondaryResults") {
        let page = collect_items(sr);
        w.related = page.items;
        w.related_continuation = page.continuation;
    }

    let mut sections = Vec::new();
    find_all(&results, "itemSectionRenderer", &mut sections);
    for sec in sections {
        if sec.get("sectionIdentifier").and_then(Value::as_str) == Some("comment-item-section") {
            w.comments_token = sec
                .pointer("/contents/0/continuationItemRenderer")
                .and_then(continuation_token);
        }
    }

    if w.comments_token.is_none()
        && let Some(panels) = r.get("engagementPanels").and_then(Value::as_array)
    {
        for panel in panels {
            let renderer = panel
                .get("engagementPanelSectionListRenderer")
                .unwrap_or(panel);
            let tid = renderer
                .get("targetId")
                .or_else(|| renderer.get("panelIdentifier"))
                .and_then(Value::as_str);
            if tid == Some("engagement-panel-comments-section")
                && let Some(tok) = find(renderer, "continuationItemRenderer").and_then(continuation_token)
            {
                w.comments_token = Some(tok);
                break;
            }
        }
    }

    if let Some(panels) = r.get("engagementPanels") {
        let mut has_panel_id = false;
        let comments_panel = panels.as_array().and_then(|arr| {
            arr.iter().find_map(|panel| {
                let renderer = panel.get("engagementPanelSectionListRenderer")?;
                let pid = renderer
                    .get("panelIdentifier")
                    .or_else(|| renderer.get("targetId"))
                    .and_then(Value::as_str);
                if pid.is_some() {
                    has_panel_id = true;
                }
                (pid == Some("engagement-panel-comments-section")).then_some(renderer)
            })
        });
        let sort_root = if comments_panel.is_some() {
            comments_panel
        } else if !has_panel_id {
            Some(panels)
        } else {
            None
        };
        if let Some(root) = sort_root
            && let Some(items) = find(root, "sortFilterSubMenuRenderer")
                .and_then(|m| m.get("subMenuItems"))
                .and_then(Value::as_array)
        {
            let tok = |i: usize| {
                items
                    .get(i)
                    .and_then(|x| x.pointer("/serviceEndpoint/continuationCommand/token"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            };
            w.comments_sort = (tok(0), tok(1));
        }
    }

    if let Some(lc) = find(r, "liveChatRenderer") {
        let sub_tok = |item: &Value| -> Option<String> {
            item.pointer("/continuation/reloadContinuationData/continuation")
                .or_else(|| item.pointer("/continuation/liveChatReplayContinuationData/continuation"))
                .or_else(|| item.pointer("/continuation/invalidationContinuationData/continuation"))
                .or_else(|| item.pointer("/continuation/timedContinuationData/continuation"))
                .or_else(|| item.pointer("/serviceEndpoint/continuationCommand/token"))
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        let sub_items = lc
            .pointer("/header/liveChatHeaderRenderer/viewSelector/sortFilterSubMenuRenderer/subMenuItems")
            .and_then(Value::as_array);
        let menu_top = sub_items.and_then(|items| items.first()).and_then(sub_tok);
        let menu_all = sub_items.and_then(|items| items.get(1)).and_then(sub_tok);
        let first = lc
            .pointer("/continuations/0")
            .and_then(Value::as_object)
            .and_then(|o| o.values().next())
            .and_then(|d| d.get("continuation"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let has_replay_cont = lc
            .pointer("/continuations/0/liveChatReplayContinuationData/continuation")
            .and_then(Value::as_str)
            .is_some()
            || sub_items.is_some_and(|items| {
                items
                    .iter()
                    .any(|it| it.pointer("/continuation/liveChatReplayContinuationData").is_some())
            });
        let is_replay = lc
            .get("isReplay")
            .and_then(Value::as_bool)
            .unwrap_or(has_replay_cont);
        let has_replay_token = has_replay_cont
            || first.is_some()
            || menu_top.is_some()
            || menu_all.is_some();
        if !is_replay || has_replay_token {
            let top = menu_top.or(first);
            let all = menu_all.or_else(|| {
                top.as_ref()
                    .map(|t| t.replacen("ggEMCAQY", "ggEMCAEY", 1))
            });
            if let (Some(t), Some(a)) = (top, all) {
                w.live_chat = Some((t, a));
                w.live_chat_is_replay = is_replay;
            }
        }
    }

    if let Some(cnt) = find(&results, "commentsEntryPointHeaderRenderer") {
        w.comment_count_text = opt_text(cnt.get("commentCount"));
    }

    w.create_comment_params = find(&results, "createCommentEndpoint")
        .or_else(|| {
            r.get("engagementPanels")
                .and_then(|p| find(p, "createCommentEndpoint"))
        })
        .or_else(|| find(r, "createCommentEndpoint"))
        .and_then(|e| e.get("createCommentParams"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut chapters = Vec::new();
    let mut found = Vec::new();
    find_all(r, "chapterRenderer", &mut found);
    for c in found {
        let start = c
            .get("timeRangeStartMillis")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            / 1000.0;
        chapters.push(Chapter {
            title: opt_text(c.get("title")).unwrap_or_default(),
            start,
            thumbnail: c.get("thumbnail").and_then(best_thumb),
        });
    }
    if chapters.is_empty() {
        let mut m = Vec::new();
        find_all(r, "macroMarkersListItemRenderer", &mut m);
        for c in m {
            if let Some(t) = opt_text(c.get("timeDescription")).and_then(|t| parse_duration(&t)) {
                chapters.push(Chapter {
                    title: opt_text(c.get("title")).unwrap_or_default(),
                    start: t as f64,
                    thumbnail: c.get("thumbnail").and_then(best_thumb),
                });
            }
        }
        chapters.sort_by(|a, b| a.start.total_cmp(&b.start));
        chapters.dedup_by(|a, b| a.start == b.start);
    }
    if chapters.is_empty() {
        chapters = chapters_from_description(&w.description);
    }
    w.chapters = chapters;

    let mut lists = Vec::new();
    find_all(r, "macroMarkersListEntity", &mut lists);
    for l in lists {
        if l.pointer("/markersList/markerType").and_then(Value::as_str)
            != Some("MARKER_TYPE_HEATMAP")
        {
            continue;
        }
        let num = |v: Option<&Value>| {
            v.and_then(|x| {
                x.as_str()
                    .and_then(|s| s.parse::<f64>().ok())
                    .or_else(|| x.as_f64())
            })
            .unwrap_or(0.0)
        };
        for m in l
            .pointer("/markersList/markers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            w.heatmap.push((
                num(m.get("startMillis")) / 1000.0,
                num(m.get("durationMillis")) / 1000.0,
                num(m.get("intensityScoreNormalized")) as f32,
            ));
        }
        break;
    }

    if let Some(pl) = results.pointer("/playlist/playlist") {
        let page = collect_items(pl.get("contents").unwrap_or(&Value::Null));
        w.playlist = Some(WatchPlaylist {
            id: s(pl, "/playlistId").unwrap_or_default(),
            title: s(pl, "/title").unwrap_or_default(),
            items: page
                .items
                .into_iter()
                .filter_map(|i| match i {
                    Item::Video(v) => Some(v),
                    _ => None,
                })
                .collect(),
        });
    }

    w
}

fn parse_chapter_timestamp(raw: &str) -> Option<u64> {
    let cleaned = raw.trim_matches(|c: char| {
        matches!(
            c,
            '(' | ')' | '[' | ']' | '-' | '–' | '—' | ':' | '|' | ',' | '.'
        )
    });
    if !cleaned.contains(':') {
        return None;
    }
    let parts: Vec<&str> = cleaned.split(':').collect();
    match parts.as_slice() {
        [m, s] => {
            if m.is_empty()
                || m.len() > 3
                || s.len() != 2
                || !m.bytes().all(|b| b.is_ascii_digit())
                || !s.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let mins: u64 = m.parse().ok()?;
            let secs: u64 = s.parse().ok()?;
            (secs < 60).then(|| mins.saturating_mul(60).saturating_add(secs))
        }
        [h, m, s] => {
            if h.is_empty()
                || h.len() > 3
                || m.len() != 2
                || s.len() != 2
                || !h.bytes().all(|b| b.is_ascii_digit())
                || !m.bytes().all(|b| b.is_ascii_digit())
                || !s.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let hrs: u64 = h.parse().ok()?;
            let mins: u64 = m.parse().ok()?;
            let secs: u64 = s.parse().ok()?;
            (mins < 60 && secs < 60).then(|| {
                hrs.saturating_mul(3600)
                    .saturating_add(mins.saturating_mul(60))
                    .saturating_add(secs)
            })
        }
        _ => None,
    }
}

pub fn chapters_from_description(desc: &str) -> Vec<Chapter> {
    let mut candidates: Vec<(u64, String)> = Vec::new();
    for line in desc.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        let mut matched = None;
        for (idx, word) in words.iter().enumerate().take(2) {
            if let Some(secs) = parse_chapter_timestamp(word) {
                matched = Some((idx, secs));
                break;
            }
        }
        if matched.is_none() && words.len() > 2 {
            let last_idx = words.len() - 1;
            if let Some(secs) = parse_chapter_timestamp(words[last_idx]) {
                matched = Some((last_idx, secs));
            }
        }
        if let Some((idx, secs)) = matched {
            let joined = words
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != idx)
                .map(|(_, w)| *w)
                .collect::<Vec<_>>()
                .join(" ");
            let title = joined
                .trim_matches(|c: char| {
                    matches!(c, '-' | '–' | '—' | ':' | '|' | '•' | '·') || c.is_whitespace()
                })
                .to_string();
            candidates.push((secs, title));
        }
    }

    for start_idx in 0..candidates.len() {
        if candidates[start_idx].0 != 0 {
            continue;
        }
        let mut seq = vec![Chapter {
            title: candidates[start_idx].1.clone(),
            start: 0.0,
            thumbnail: None,
        }];
        let mut last_secs = 0u64;
        for &(secs, ref title) in &candidates[start_idx + 1..] {
            if secs == 0 && seq.len() == 1 {
                break;
            }
            if secs > last_secs {
                last_secs = secs;
                seq.push(Chapter {
                    title: title.clone(),
                    start: secs as f64,
                    thumbnail: None,
                });
            }
        }
        if seq.len() >= 3 {
            return seq;
        }
    }
    Vec::new()
}

fn comment_emojis(props: &Value) -> Vec<(String, String)> {
    let Some(content) = props.pointer("/content/content").and_then(Value::as_str) else {
        return Vec::new();
    };
    let Some(runs) = props
        .pointer("/content/attachmentRuns")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let units: Vec<u16> = content.encode_utf16().collect();
    let mut out: Vec<(String, String)> = Vec::new();
    for r in runs {
        let Some(url) = r
            .pointer("/element/type/imageType/image/sources/0/url")
            .and_then(Value::as_str)
        else {
            continue;
        };
        if url.contains("/s/gaming/emoji/") {
            continue;
        }
        let start = r.get("startIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
        let len = r.get("length").and_then(Value::as_u64).unwrap_or(0) as usize;
        let Some(span) = start.checked_add(len).and_then(|end| units.get(start..end)) else {
            continue;
        };
        let code = String::from_utf16_lossy(span);
        if code.trim().is_empty() || out.iter().any(|(c, _)| *c == code) {
            continue;
        }
        let url = match url.rsplit_once('=') {
            Some((base, _)) if url.contains("googleusercontent.com") || url.contains("ggpht.com") => {
                format!("{base}=w40-h40-c-k-nd")
            }
            _ => url.to_string(),
        };
        out.push((code, url));
    }
    out
}

fn parse_comments(r: &Value) -> CommentPage {
    let mut page = CommentPage::default();
    let mut payloads = HashMap::new();
    let mut toolbar_states = HashMap::new();
    let mut toolbar_surfaces = HashMap::new();
    let mut surfaces = HashMap::new();
    if let Some(muts) = r
        .pointer("/frameworkUpdates/entityBatchUpdate/mutations")
        .and_then(Value::as_array)
    {
        for m in muts {
            let key = m
                .get("entityKey")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if let Some(p) = m.pointer("/payload/commentEntityPayload") {
                payloads.insert(key, p.clone());
            } else if let Some(p) = m.pointer("/payload/engagementToolbarStateEntityPayload") {
                toolbar_states.insert(key, p.clone());
            } else if let Some(p) = m.pointer("/payload/engagementToolbarSurfaceEntityPayload") {
                toolbar_surfaces.insert(key, p.clone());
            } else if let Some(p) = m.pointer("/payload/commentSurfaceEntityPayload") {
                surfaces.insert(key, p.clone());
            }
        }
    }

    let mut lists = Vec::new();
    for key in ["onResponseReceivedEndpoints", "onResponseReceivedActions"] {
        if let Some(arr) = r.get(key).and_then(Value::as_array) {
            for e in arr {
                for k in [
                    "reloadContinuationItemsCommand",
                    "appendContinuationItemsAction",
                ] {
                    if let Some(items) = e
                        .pointer(&format!("/{k}/continuationItems"))
                        .and_then(Value::as_array)
                    {
                        lists.extend(items.iter().cloned());
                    }
                }
            }
        }
    }

    for it in &lists {
        if page.create_comment_params.is_none()
            && let Some(sb) = it
                .get("commentsSimpleboxRenderer")
                .or_else(|| find(it, "commentsSimpleboxRenderer"))
        {
            page.create_comment_params = find(sb, "createCommentEndpoint")
                .and_then(|ep| ep.get("createCommentParams"))
                .and_then(Value::as_str)
                .map(str::to_string);
        }

        if let Some(h) = it.get("commentsHeaderRenderer") {
            page.count_text = opt_text(h.get("countText"));
            if page.create_comment_params.is_none() {
                page.create_comment_params = find(h, "createCommentEndpoint")
                    .and_then(|ep| ep.get("createCommentParams"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            if let Some(items) = h
                .pointer("/sortMenu/sortFilterSubMenuRenderer/subMenuItems")
                .and_then(Value::as_array)
            {
                page.sort_top_token = items
                    .first()
                    .and_then(|i| i.pointer("/serviceEndpoint/continuationCommand/token"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                page.sort_new_token = items
                    .get(1)
                    .and_then(|i| i.pointer("/serviceEndpoint/continuationCommand/token"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
        }

        let (vm, thread) = if let Some(t) = it.get("commentThreadRenderer") {
            (
                t.get("commentViewModel")
                    .map(|c| c.get("commentViewModel").unwrap_or(c)),
                Some(t),
            )
        } else if let Some(c) = it.get("commentViewModel") {
            (Some(c), None)
        } else {
            (None, None)
        };

        if let Some(vm) = vm {
            let key = vm
                .get("commentKey")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(p) = payloads.get(key) {
                let props = p.get("properties").cloned().unwrap_or(Value::Null);
                let author = p.get("author").cloned().unwrap_or(Value::Null);
                let toolbar = p.get("toolbar").cloned().unwrap_or(Value::Null);
                let state_key = vm
                    .get("toolbarStateKey")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let toolbar_state = toolbar_states.get(state_key);
                let hearted = toolbar_state
                    .and_then(|st| st.get("heartState"))
                    .and_then(Value::as_str)
                    .is_some_and(|st| st.contains("HEARTED") && !st.contains("UNHEARTED"));
                let like_state = toolbar_state
                    .and_then(|st| st.get("likeState"))
                    .and_then(Value::as_str);
                let is_liked = like_state == Some("TOOLBAR_LIKE_STATE_LIKED");
                let is_disliked = like_state == Some("TOOLBAR_LIKE_STATE_DISLIKED");

                let surf_key = vm
                    .get("toolbarSurfaceKey")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let toolbar_surface = toolbar_surfaces.get(surf_key);
                let comment_surface = vm
                    .get("commentSurfaceKey")
                    .and_then(Value::as_str)
                    .and_then(|k| surfaces.get(k));
                let action_tok = |field: &str| -> Option<String> {
                    toolbar_surface
                        .and_then(|sf| sf.get(field))
                        .and_then(|cmd| find(cmd, "performCommentActionEndpoint"))
                        .and_then(|ep| ep.get("action"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                };
                let reply_params = toolbar_surface
                    .and_then(|sf| sf.get("replyCommand").or(Some(sf)))
                    .and_then(|cmd| find(cmd, "createCommentReplyEndpoint"))
                    .and_then(|ep| ep.get("createReplyParams"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let edit_params = toolbar_surface
                    .and_then(extract_comment_edit_params)
                    .or_else(|| comment_surface.and_then(extract_comment_edit_params))
                    .or_else(|| extract_comment_edit_params(vm));
                let delete_token = toolbar_surface
                    .and_then(extract_comment_delete_token)
                    .or_else(|| comment_surface.and_then(extract_comment_delete_token))
                    .or_else(|| extract_comment_delete_token(vm));
                let is_owner = author
                    .get("isCurrentUser")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || edit_params.is_some()
                    || delete_token.is_some();

                let replies_token = thread
                    .and_then(|t| t.pointer("/replies/commentRepliesRenderer/contents"))
                    .and_then(Value::as_array)
                    .and_then(|a| a.iter().find_map(|c| c.get("continuationItemRenderer")))
                    .and_then(continuation_token);
                page.comments.push(Comment {
                    id: s(&props, "/commentId").unwrap_or_default(),
                    author: s(&author, "/displayName").unwrap_or_default(),
                    author_id: s(&author, "/channelId"),
                    author_avatar: s(&author, "/avatarThumbnailUrl"),
                    text: s(&props, "/content/content").unwrap_or_default(),
                    published: s(&props, "/publishedTime").unwrap_or_default(),
                    likes: if is_liked {
                        s(&toolbar, "/likeCountLiked")
                            .filter(|v| !v.trim().is_empty())
                            .or_else(|| s(&toolbar, "/likeCountNotliked"))
                    } else {
                        s(&toolbar, "/likeCountNotliked")
                    }
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                    reply_count: s(&toolbar, "/replyCount").unwrap_or_default(),
                    replies_token,
                    is_creator: author
                        .get("isCreator")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    is_verified: author
                        .get("isVerified")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    is_pinned: vm.get("pinnedText").is_some(),
                    hearted,
                    emojis: comment_emojis(&props),
                    image: comment_surface
                        .and_then(|s| {
                            s.pointer("/imageAttachmentViewModel/commentImageAttachmentViewModel")
                        })
                        .and_then(|a| {
                            let url = a.pointer("/image/sources/0/url")?.as_str()?.to_string();
                            let ratio =
                                a.get("aspectRatio").and_then(Value::as_f64).unwrap_or(1.0) as f32;
                            Some((url, ratio.clamp(0.2, 5.0)))
                        }),
                    is_liked,
                    is_disliked,
                    reply_params,
                    like_token: action_tok("likeCommand"),
                    unlike_token: action_tok("unlikeCommand"),
                    dislike_token: action_tok("dislikeCommand"),
                    undislike_token: action_tok("undislikeCommand"),
                    is_owner,
                    delete_token,
                    edit_params,
                });
            }
        } else if let Some(cr) = thread
            .and_then(|t| t.pointer("/comment/commentRenderer"))
            .or_else(|| it.get("commentRenderer"))
            && let Some(comment) = parse_legacy_comment_renderer(cr, thread)
        {
            page.comments.push(comment);
        }

        if let Some(c) = it.get("continuationItemRenderer") {
            page.continuation = continuation_token(c);
        }
    }

    page
}

fn chat_runs_and_text(msg: Option<&Value>) -> (String, Vec<ChatRun>) {
    let Some(runs) = msg.and_then(|m| m.get("runs")).and_then(Value::as_array) else {
        let plain = msg.map(text).unwrap_or_default();
        let out_runs = if plain.is_empty() {
            Vec::new()
        } else {
            vec![ChatRun {
                text: Some(plain.clone()),
                emoji_url: None,
                emoji_alt: None,
            }]
        };
        return (plain, out_runs);
    };
    let mut out_text = String::new();
    let mut out_runs = Vec::with_capacity(runs.len());
    for r in runs {
        if let Some(t) = r.get("text").and_then(Value::as_str) {
            out_text.push_str(t);
            out_runs.push(ChatRun {
                text: Some(t.to_string()),
                emoji_url: None,
                emoji_alt: None,
            });
        } else if let Some(e) = r.get("emoji") {
            let custom = e
                .get("isCustomEmoji")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let alt = if custom {
                e.pointer("/shortcuts/0").and_then(Value::as_str)
            } else {
                e.get("emojiId").and_then(Value::as_str)
            }
            .or_else(|| {
                e.pointer("/image/accessibility/accessibilityData/label")
                    .and_then(Value::as_str)
            })
            .or_else(|| e.get("emojiId").and_then(Value::as_str))
            .or_else(|| e.pointer("/shortcuts/0").and_then(Value::as_str));
            if let Some(s) = alt {
                out_text.push_str(s);
            }
            let emoji_url = e
                .pointer("/image/thumbnails/0/url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(fix_url);
            out_runs.push(ChatRun {
                text: None,
                emoji_url,
                emoji_alt: alt.map(str::to_string),
            });
        }
    }
    (out_text, out_runs)
}

fn chat_message(item: &Value) -> Option<ChatMessage> {
    let (r, paid) = if let Some(r) = item.get("liveChatTextMessageRenderer") {
        (r, None)
    } else {
        let r = item.get("liveChatPaidMessageRenderer")?;
        (r, opt_text(r.get("purchaseAmountText")))
    };
    let mut role = ChatRole::Viewer;
    let mut verified = false;
    for b in r
        .get("authorBadges")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let b = b.get("liveChatAuthorBadgeRenderer").unwrap_or(b);
        match b.pointer("/icon/iconType").and_then(Value::as_str) {
            Some("OWNER") => role = ChatRole::Owner,
            Some("MODERATOR") if role != ChatRole::Owner => role = ChatRole::Moderator,
            Some("VERIFIED") => verified = true,
            None if b.get("customThumbnail").is_some() && role == ChatRole::Viewer => {
                role = ChatRole::Member;
            }
            _ => {}
        }
    }
    let (text, runs) = chat_runs_and_text(r.get("message"));
    Some(ChatMessage {
        id: r
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        author: opt_text(r.get("authorName")).unwrap_or_default(),
        author_photo: r.get("authorPhoto").and_then(best_thumb),
        text,
        runs,
        role,
        verified,
        paid,
    })
}

pub(crate) fn parse_live_chat_response(r: &Value) -> Result<ChatBatch> {
    let c = r
        .pointer("/continuationContents/liveChatContinuation")
        .ok_or_else(|| YtError::UnexpectedResponse("chat has ended".into()))?;
    let mut batch = ChatBatch {
        timeout_ms: 5000,
        ..Default::default()
    };
    let mut saw_replay_action = false;
    for a in c
        .get("actions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(m) = a.pointer("/addChatItemAction/item").and_then(chat_message) {
            batch.messages.push(m);
        } else if let Some(replay_actions) = a
            .pointer("/replayChatItemAction/actions")
            .and_then(Value::as_array)
        {
            saw_replay_action = true;
            for ra in replay_actions {
                if let Some(m) = ra.pointer("/addChatItemAction/item").and_then(chat_message) {
                    batch.messages.push(m);
                }
            }
        }
    }
    let has_replay_cont = c
        .pointer("/continuations/0/liveChatReplayContinuationData")
        .is_some();
    if let Some(next) = c
        .pointer("/continuations/0")
        .and_then(Value::as_object)
        .and_then(|o| o.values().next())
    {
        batch.next = next
            .get("continuation")
            .and_then(Value::as_str)
            .map(str::to_string);
        batch.timeout_ms = next
            .get("timeoutMs")
            .and_then(Value::as_u64)
            .unwrap_or(5000);
    }
    batch.is_replay = c
        .get("isReplay")
        .and_then(Value::as_bool)
        .unwrap_or(has_replay_cont || saw_replay_action);
    batch.send_params = c
        .get("actionPanel")
        .and_then(|ap| find(ap, "sendLiveChatMessageEndpoint"))
        .or_else(|| find(c, "sendLiveChatMessageEndpoint"))
        .and_then(|ep| ep.get("params"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok(batch)
}

fn parse_notification_pref_kind(icon: &str, label: &str) -> Option<ChannelNotificationPref> {
    match icon {
        "NOTIFICATIONS_ACTIVE" | "NOTIFICATIONS_ALL" => return Some(ChannelNotificationPref::All),
        "NOTIFICATIONS_NONE" | "NOTIFICATIONS" => {
            return Some(ChannelNotificationPref::Personalized);
        }
        "NOTIFICATIONS_OFF" => return Some(ChannelNotificationPref::None),
        _ => {}
    }
    let low = label.trim().to_ascii_lowercase();
    if low == "all" {
        Some(ChannelNotificationPref::All)
    } else if low == "personalized" || low == "occasional" {
        Some(ChannelNotificationPref::Personalized)
    } else if low == "none" {
        Some(ChannelNotificationPref::None)
    } else {
        None
    }
}

fn parse_notification_preference(
    root: &Value,
) -> (
    Option<ChannelNotificationPref>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let mut pref = None;
    let mut all_params = None;
    let mut personalized_params = None;
    let mut none_params = None;

    let btn = find(root, "subscriptionNotificationToggleButtonRenderer").or_else(|| {
        find(root, "notificationPreferenceButton")
            .and_then(|n| n.get("subscriptionNotificationToggleButtonRenderer"))
    });
    let search_root = btn.unwrap_or(root);

    if let Some(b) = btn {
        let current_state_id = b.get("currentStateId").and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
        });
        if let Some(sid) = current_state_id {
            if let Some(states) = b.get("states").and_then(Value::as_array) {
                for st in states {
                    let st_id = st.get("stateId").and_then(|v| {
                        v.as_i64()
                            .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
                    });
                    if st_id == Some(sid) {
                        let icon = st
                            .pointer("/state/buttonRenderer/icon/iconType")
                            .or_else(|| find(st, "iconType"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        pref = parse_notification_pref_kind(icon, "");
                        if pref.is_some() {
                            break;
                        }
                    }
                }
            }
            if pref.is_none() {
                pref = match sid {
                    2 => Some(ChannelNotificationPref::All),
                    3 => Some(ChannelNotificationPref::Personalized),
                    0 => Some(ChannelNotificationPref::None),
                    _ => None,
                };
            }
        }
    }

    let mut menu_items = Vec::new();
    find_all(search_root, "menuServiceItemRenderer", &mut menu_items);
    for item in menu_items {
        let Some(params) = find(item, "modifyChannelNotificationPreferenceEndpoint")
            .and_then(|ep| ep.get("params"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            continue;
        };
        let icon = item
            .pointer("/icon/iconType")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let label = item.get("text").map(text).unwrap_or_default();
        if let Some(kind) = parse_notification_pref_kind(icon, &label) {
            match kind {
                ChannelNotificationPref::All if all_params.is_none() => {
                    all_params = Some(params);
                }
                ChannelNotificationPref::Personalized if personalized_params.is_none() => {
                    personalized_params = Some(params);
                }
                ChannelNotificationPref::None if none_params.is_none() => {
                    none_params = Some(params);
                }
                _ => {}
            }
            if pref.is_none() && item.get("isSelected").and_then(Value::as_bool) == Some(true) {
                pref = Some(kind);
            }
        }
    }

    if all_params.is_none() && personalized_params.is_none() && none_params.is_none() {
        let mut list_items = Vec::new();
        find_all(search_root, "listItemViewModel", &mut list_items);
        for item in list_items {
            let Some(params) = find(item, "modifyChannelNotificationPreferenceEndpoint")
                .and_then(|ep| ep.get("params"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            else {
                continue;
            };
            let icon = find(item, "imageName")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let label = item
                .pointer("/title/content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(kind) = parse_notification_pref_kind(icon, label) {
                match kind {
                    ChannelNotificationPref::All if all_params.is_none() => {
                        all_params = Some(params);
                    }
                    ChannelNotificationPref::Personalized if personalized_params.is_none() => {
                        personalized_params = Some(params);
                    }
                    ChannelNotificationPref::None if none_params.is_none() => {
                        none_params = Some(params);
                    }
                    _ => {}
                }
            }
        }
    }

    (pref, all_params, personalized_params, none_params)
}

fn pb_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
}

fn pb_bytes(out: &mut Vec<u8>, field_num: u64, bytes: &[u8]) {
    pb_varint(out, (field_num << 3) | 2);
    pb_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn pb_varint_field(out: &mut Vec<u8>, field_num: u64, v: u64) {
    pb_varint(out, field_num << 3);
    pb_varint(out, v);
}

fn encode_post_comments_continuation(post_id: &str, channel_id: &str) -> String {
    let mut comment_data = Vec::new();
    pb_varint_field(&mut comment_data, 15, 2);
    pb_varint_field(&mut comment_data, 25, 0);
    pb_bytes(&mut comment_data, 29, post_id.as_bytes());
    pb_bytes(&mut comment_data, 30, channel_id.as_bytes());

    let mut container = Vec::new();
    pb_bytes(&mut container, 4, &comment_data);
    pb_varint_field(&mut container, 7, 0);
    pb_bytes(&mut container, 8, b"comments-section");

    let mut details = Vec::new();
    pb_bytes(&mut details, 2, b"posts");
    pb_bytes(&mut details, 53, &container);

    let details_b64 = base64::engine::general_purpose::URL_SAFE.encode(&details);
    let proto_data: String =
        url::form_urlencoded::byte_serialize(details_b64.as_bytes()).collect();

    let mut inner = Vec::new();
    pb_bytes(&mut inner, 2, b"FEcomment_post_detail_page_web_top_level");
    pb_bytes(&mut inner, 3, proto_data.as_bytes());

    let mut outer = Vec::new();
    pb_bytes(&mut outer, 80_226_972, &inner);

    let cont_b64 = base64::engine::general_purpose::STANDARD.encode(&outer);
    url::form_urlencoded::byte_serialize(cont_b64.as_bytes()).collect()
}

fn is_post_comments_continuation(token: &str) -> bool {
    let decoded_uri: String = url::form_urlencoded::parse(format!("t={token}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| token.to_string());
    let unpadded = decoded_uri.trim_end_matches('=');
    let Ok(bytes) = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(unpadded)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(unpadded))
    else {
        return false;
    };
    const MARKER: &[u8] = b"FEcomment_post_detail_page_web_top_level";
    bytes.windows(MARKER.len()).any(|w| w == MARKER)
}

fn extract_channel_id_from_post_params(params: &str) -> Option<String> {
    let decoded_uri: String = url::form_urlencoded::parse(format!("p={params}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| params.to_string());
    let clean = decoded_uri.trim_end_matches('=');
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(clean)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(clean))
        .ok()?;
    let raw = String::from_utf8_lossy(&bytes);
    let idx = raw.find("UC")?;
    let candidate: String = raw[idx..].chars().take(24).collect();
    (candidate.len() == 24
        && candidate
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
    .then_some(candidate)
}

fn extract_post_comments_token(
    rb: &Value,
    fallback_post_id: &str,
    author_id: Option<&str>,
) -> Option<String> {
    if let Some(tok) = find(rb, "continuationCommand")
        .and_then(|cc| cc.get("token"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(tok.to_string());
    }

    let be = find(rb, "browseEndpoint")?;
    let browse_id = be.get("browseId").and_then(Value::as_str).unwrap_or_default();
    let canonical = be
        .get("canonicalBaseUrl")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let cmd_url = find(rb, "webCommandMetadata")
        .and_then(|m| m.get("url"))
        .and_then(Value::as_str)
        .unwrap_or_default();

    let post_url = if canonical.contains("/post/") {
        canonical
    } else if cmd_url.contains("/post/") {
        cmd_url
    } else {
        ""
    };
    if post_url.is_empty() && browse_id != "FEpost_detail" {
        return None;
    }

    let post_id = post_url
        .split("/post/")
        .nth(1)
        .map(|s| s.split(['/', '?', '#']).next().unwrap_or_default())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_post_id);
    if post_id.is_empty() {
        return None;
    }

    let channel_id = author_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            be.get("params")
                .and_then(Value::as_str)
                .and_then(extract_channel_id_from_post_params)
        })
        .unwrap_or_default();

    Some(encode_post_comments_continuation(post_id, &channel_id))
}

fn extract_comment_edit_params(v: &Value) -> Option<String> {
    find(v, "updateCommentEndpoint")
        .and_then(|ep| ep.get("updateCommentParams"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_comment_delete_token(v: &Value) -> Option<String> {
    if let Some(tok) = v
        .get("deleteCommand")
        .and_then(|cmd| find(cmd, "performCommentActionEndpoint"))
        .and_then(|ep| ep.get("action"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(tok.to_string());
    }

    let mut menu_items = Vec::new();
    find_all(v, "menuServiceItemRenderer", &mut menu_items);
    find_all(v, "menuNavigationItemRenderer", &mut menu_items);
    for item in menu_items {
        let icon = item
            .pointer("/icon/iconType")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let label = item
            .get("text")
            .map(text)
            .unwrap_or_default()
            .to_lowercase();
        if (matches!(icon, "DELETE" | "TRASH" | "REMOVE") || label.contains("delete"))
            && let Some(tok) = find(item, "performCommentActionEndpoint")
                .and_then(|ep| ep.get("action"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            return Some(tok.to_string());
        }
    }

    let mut list_items = Vec::new();
    find_all(v, "listItemViewModel", &mut list_items);
    for item in list_items {
        let icon = find(item, "imageName")
            .or_else(|| find(item, "iconType"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let label = item
            .pointer("/title/content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_lowercase();
        if (matches!(icon, "DELETE" | "TRASH" | "REMOVE") || label.contains("delete"))
            && let Some(tok) = find(item, "performCommentActionEndpoint")
                .and_then(|ep| ep.get("action"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            return Some(tok.to_string());
        }
    }

    None
}

fn parse_legacy_comment_renderer(cr: &Value, thread: Option<&Value>) -> Option<Comment> {
    let id = s(cr, "/commentId")?;
    let author = opt_text(cr.get("authorText")).unwrap_or_default();
    let author_id = cr
        .pointer("/authorEndpoint/browseEndpoint/browseId")
        .or_else(|| cr.pointer("/authorText/runs/0/navigationEndpoint/browseEndpoint/browseId"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let author_avatar = cr.get("authorThumbnail").and_then(small_thumb);
    let text = opt_text(cr.get("contentText")).unwrap_or_default();
    let published = opt_text(cr.get("publishedTimeText")).unwrap_or_default();
    let likes = opt_text(cr.get("voteCount"))
        .unwrap_or_default()
        .trim()
        .to_string();
    let reply_count = cr
        .get("replyCount")
        .and_then(|v| {
            v.as_u64()
                .map(|n| if n > 0 { n.to_string() } else { String::new() })
                .or_else(|| opt_text(Some(v)))
        })
        .unwrap_or_default();
    let replies_token = thread
        .and_then(|t| t.pointer("/replies/commentRepliesRenderer/contents"))
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find_map(|c| c.get("continuationItemRenderer")))
        .and_then(continuation_token);

    let is_creator = cr
        .get("authorIsChannelOwner")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_verified = cr.get("authorCommentBadge").is_some_and(|b| {
        let br = b.get("authorCommentBadgeRenderer").unwrap_or(b);
        let icon = br.pointer("/icon/iconType").and_then(Value::as_str);
        matches!(
            icon,
            Some("CHECK" | "CHECK_CIRCLE_THICK" | "CHECK_CIRCLE_FILLED" | "OFFICIAL_ARTIST_BADGE")
        ) || is_verified_badge_renderer(br)
    }) || has_verified_badge(cr);
    let is_pinned = cr.get("pinnedCommentBadge").is_some()
        || thread
            .and_then(|t| t.get("renderingPriority"))
            .and_then(Value::as_str)
            == Some("RENDERING_PRIORITY_PINNED_COMMENT");

    let cab = cr.pointer("/actionButtons/commentActionButtonsRenderer");
    let hearted = cab
        .and_then(|c| c.pointer("/creatorHeart/creatorHeartRenderer/isHearted"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let vote_status = cr.get("voteStatus").and_then(Value::as_str);
    let is_liked = cr
        .get("isLiked")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || vote_status == Some("LIKE");
    let is_disliked = vote_status == Some("DISLIKE");

    let toggle_tok = |btn_key: &str, ep_key: &str| -> Option<String> {
        cab.and_then(|c| c.get(btn_key))
            .map(|b| b.get("toggleButtonRenderer").unwrap_or(b))
            .and_then(|tb| tb.get(ep_key))
            .and_then(|ep| find(ep, "performCommentActionEndpoint"))
            .and_then(|p| p.get("action"))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let reply_params = cab
        .and_then(|c| c.get("replyButton"))
        .and_then(|rb| find(rb, "createCommentReplyEndpoint"))
        .and_then(|ep| ep.get("createReplyParams"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let edit_params = cr
        .get("actionMenu")
        .and_then(extract_comment_edit_params)
        .or_else(|| extract_comment_edit_params(cr));
    let delete_token = cr
        .get("actionMenu")
        .and_then(extract_comment_delete_token)
        .or_else(|| extract_comment_delete_token(cr));
    let is_owner = cr
        .get("isOwner")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || edit_params.is_some()
        || delete_token.is_some();

    Some(Comment {
        id,
        author,
        author_id,
        author_avatar,
        text,
        published,
        likes,
        reply_count,
        replies_token,
        is_creator,
        is_verified,
        is_pinned,
        hearted,
        emojis: Vec::new(),
        image: None,
        is_liked,
        is_disliked,
        reply_params,
        like_token: toggle_tok("likeButton", "defaultServiceEndpoint"),
        unlike_token: toggle_tok("likeButton", "toggledServiceEndpoint"),
        dislike_token: toggle_tok("dislikeButton", "defaultServiceEndpoint"),
        undislike_token: toggle_tok("dislikeButton", "toggledServiceEndpoint"),
        is_owner,
        delete_token,
        edit_params,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lockup(id: &str, title: &str) -> Value {
        json!({
            "lockupViewModel": {
                "contentId": id,
                "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                "metadata": {
                    "lockupMetadataViewModel": {
                        "title": { "content": title }
                    }
                }
            }
        })
    }

    #[test]
    fn ads_are_skipped() {
        let mut ad_lockup = lockup("adVid000001", "Buy now");
        ad_lockup["lockupViewModel"]["rendererContext"] =
            json!({ "loggingContext": { "adClientParams": { "x": 1 } } });
        let feed = json!({
            "contents": [
                { "richItemRenderer": { "content": lockup("realVid0001", "A real video") } },
                { "richItemRenderer": { "content": { "adSlotRenderer": { "fulfillmentContent": { "fulfilledLayout": {
                    "inFeedAdLayoutRenderer": { "renderingContent": lockup("adVid000002", "Promo") }
                } } } } } },
                { "richItemRenderer": { "content": ad_lockup } },
                { "searchPyvRenderer": { "ads": [{ "videoRenderer": { "videoId": "adVid000003", "title": { "simpleText": "Ad" } } }] } },
                { "videoRenderer": { "videoId": "adVid000004", "title": { "simpleText": "Sponsored" },
                    "badges": [{ "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_AD", "label": "Ad" } }] } },
                { "videoRenderer": { "videoId": "realVid0002", "title": { "simpleText": "Another real one" },
                    "badges": [{ "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_SIMPLE", "label": "New" } }] } }
            ]
        });
        let ids: Vec<String> = collect_items(&feed)
            .items
            .iter()
            .filter_map(|i| i.as_video().map(|v| v.id.clone()))
            .collect();
        assert_eq!(ids, vec!["realVid0001", "realVid0002"]);
    }

    #[test]
    fn search_filter_encoding() {
        let f = SearchFilter {
            kind: 1,
            ..Default::default()
        };
        assert_eq!(f.encode().as_deref(), Some("EgIQAQ=="));
        let f = SearchFilter {
            sort: 2,
            ..Default::default()
        };
        assert_eq!(f.encode().as_deref(), Some("CAI="));
    }

    #[test]
    fn url_parsing() {
        assert_eq!(
            parse_youtube_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            Some(ResolvedUrl::Video("dQw4w9WgXcQ".into()))
        );
        assert_eq!(
            parse_youtube_url("https://youtu.be/dQw4w9WgXcQ?t=1"),
            Some(ResolvedUrl::VideoAt {
                video_id: "dQw4w9WgXcQ".into(),
                playlist_id: None,
                start_secs: Some(1),
            })
        );
        assert_eq!(
            parse_youtube_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=x&t=1h2m3s"),
            Some(ResolvedUrl::VideoAt {
                video_id: "dQw4w9WgXcQ".into(),
                playlist_id: Some("x".into()),
                start_secs: Some(3723),
            })
        );
        assert_eq!(
            parse_youtube_url("youtube.com/watch?v=dQw4w9WgXcQ"),
            Some(ResolvedUrl::Video("dQw4w9WgXcQ".into()))
        );
        assert_eq!(
            parse_youtube_url("youtube.com/watch?v=dQw4w9WgXcQ&t=1m30s"),
            Some(ResolvedUrl::VideoAt {
                video_id: "dQw4w9WgXcQ".into(),
                playlist_id: None,
                start_secs: Some(90),
            })
        );
        assert_eq!(
            parse_youtube_url("m.youtube.com/watch?v=dQw4w9WgXcQ&t=90s"),
            Some(ResolvedUrl::VideoAt {
                video_id: "dQw4w9WgXcQ".into(),
                playlist_id: None,
                start_secs: Some(90),
            })
        );
        assert_eq!(
            parse_youtube_url("youtu.be/dQw4w9WgXcQ"),
            Some(ResolvedUrl::Video("dQw4w9WgXcQ".into()))
        );
        assert_eq!(
            parse_youtube_url("m.youtube.com/shorts/oImytUi5y-w"),
            Some(ResolvedUrl::Short("oImytUi5y-w".into()))
        );
        assert_eq!(
            parse_youtube_url("https://www.youtube.com/shorts/oImytUi5y-w"),
            Some(ResolvedUrl::Short("oImytUi5y-w".into()))
        );
        assert_eq!(
            parse_youtube_url("https://youtu.be/dQw4w9WgXcQextrajunk"),
            None
        );
        assert_eq!(
            parse_youtube_url("https://www.youtube.com/watch?v=dQw4w9WgXcQextra"),
            None
        );
        assert_eq!(
            parse_youtube_url("https://notyoutube.com/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(
            parse_youtube_url("https://www.youtube.com/v/dQw4w9WgXcQ"),
            Some(ResolvedUrl::Video("dQw4w9WgXcQ".into()))
        );
        assert_eq!(
            parse_youtube_url("https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?t=1:30"),
            Some(ResolvedUrl::VideoAt {
                video_id: "dQw4w9WgXcQ".into(),
                playlist_id: None,
                start_secs: Some(90),
            })
        );
        assert_eq!(
            parse_youtube_url("youtube-nocookie.com/v/dQw4w9WgXcQ?t=1:02:03"),
            Some(ResolvedUrl::VideoAt {
                video_id: "dQw4w9WgXcQ".into(),
                playlist_id: None,
                start_secs: Some(3723),
            })
        );
        assert_eq!(
            parse_youtube_url("https://youtu.be/dQw4w9WgXcQ?t=90.5"),
            Some(ResolvedUrl::VideoAt {
                video_id: "dQw4w9WgXcQ".into(),
                playlist_id: None,
                start_secs: Some(90),
            })
        );
        assert_eq!(
            parse_youtube_url("https://youtu.be/dQw4w9WgXcQ?t=90.5s"),
            Some(ResolvedUrl::VideoAt {
                video_id: "dQw4w9WgXcQ".into(),
                playlist_id: None,
                start_secs: Some(90),
            })
        );
        assert_eq!(
            parse_youtube_url("https://notyoutube-nocookie.com/embed/dQw4w9WgXcQ"),
            None
        );
    }

    #[test]
    fn chapters_from_description_supports_trailing_and_pre_zero_promo() {
        let desc = "\
Check the highlight at 5:12!\n\
Shot in 16:9 aspect ratio.\n\
\n\
Intro - 0:00\n\
Chapter Name (1:23)\n\
Out of order note 0:45\n\
Deep Dive [4:56]\n\
Flashback mention 2:10\n";
        let chapters = chapters_from_description(desc);
        assert_eq!(chapters.len(), 3);
        assert_eq!(chapters[0].title, "Intro");
        assert_eq!(chapters[0].start, 0.0);
        assert_eq!(chapters[1].title, "Chapter Name");
        assert_eq!(chapters[1].start, 83.0);
        assert_eq!(chapters[2].title, "Deep Dive");
        assert_eq!(chapters[2].start, 296.0);
    }

    #[test]
    fn resolved_endpoint_extraction() {
        assert_eq!(
            extract_resolved_endpoint(&json!({
                "watchEndpoint": {
                    "videoId": "dQw4w9WgXcQ",
                    "playlistId": "PL12345",
                    "startTimeSeconds": 42
                }
            })),
            Some(ResolvedUrl::VideoAt {
                video_id: "dQw4w9WgXcQ".into(),
                playlist_id: Some("PL12345".into()),
                start_secs: Some(42),
            })
        );
        assert_eq!(
            extract_resolved_endpoint(&json!({
                "watchEndpoint": {
                    "videoId": "dQw4w9WgXcQ",
                    "playlistId": "",
                    "startTimeSeconds": 95.8
                }
            })),
            Some(ResolvedUrl::VideoAt {
                video_id: "dQw4w9WgXcQ".into(),
                playlist_id: None,
                start_secs: Some(95),
            })
        );
        assert_eq!(
            extract_resolved_endpoint(&json!({
                "watchEndpoint": {
                    "videoId": "dQw4w9WgXcQ",
                    "startTimeSeconds": "120"
                }
            })),
            Some(ResolvedUrl::VideoAt {
                video_id: "dQw4w9WgXcQ".into(),
                playlist_id: None,
                start_secs: Some(120),
            })
        );
        assert_eq!(
            extract_resolved_endpoint(&json!({
                "watchEndpoint": { "videoId": "dQw4w9WgXcQ" }
            })),
            Some(ResolvedUrl::Video("dQw4w9WgXcQ".into()))
        );
        assert_eq!(
            extract_resolved_endpoint(&json!({
                "browseEndpoint": { "browseId": "UCuAXFkgsw1L7xaCfnd5JJOw" }
            })),
            Some(ResolvedUrl::Channel("UCuAXFkgsw1L7xaCfnd5JJOw".into()))
        );
        assert_eq!(
            extract_resolved_endpoint(&json!({
                "browseEndpoint": { "browseId": "VLPLrAXtmErZgOeiKm4sgNOknGvNjby9efdf" }
            })),
            Some(ResolvedUrl::Playlist(
                "PLrAXtmErZgOeiKm4sgNOknGvNjby9efdf".into()
            ))
        );
        assert_eq!(
            extract_resolved_endpoint(&json!({
                "browseEndpoint": { "browseId": "FEwhat_to_watch" }
            })),
            None
        );
    }

    #[test]
    fn video_card_and_community_post_parsing() {
        let feed = json!({
            "contents": {
                "richGridRenderer": {
                    "contents": [
                        {
                            "richItemRenderer": {
                                "content": {
                                    "videoCardRenderer": {
                                        "videoId": "vc123456789",
                                        "title": { "simpleText": "Card Video" },
                                        "lengthText": { "simpleText": "4:20" },
                                        "bylineText": {
                                            "runs": [{
                                                "text": "Card Author",
                                                "navigationEndpoint": {
                                                    "browseEndpoint": { "browseId": "UCcard123" }
                                                }
                                            }]
                                        },
                                        "metadataText": { "simpleText": "12K views · 2 days ago" },
                                        "thumbnail": {
                                            "thumbnails": [{ "url": "https://i.ytimg.com/vi/vc123456789/hq720.jpg", "width": 1280, "height": 720 }]
                                        },
                                        "channelThumbnailSupportedRenderers": {
                                            "channelThumbnailWithLinkRenderer": {
                                                "thumbnail": {
                                                    "thumbnails": [{ "url": "https://yt3.ggpht.com/av.jpg", "width": 88, "height": 88 }]
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        {
                            "richItemRenderer": {
                                "content": {
                                    "backstagePostThreadRenderer": {
                                        "post": {
                                            "backstagePostRenderer": {
                                                "postId": "UgxPost123",
                                                "authorText": { "runs": [{ "text": "Creator" }] },
                                                "authorEndpoint": { "browseEndpoint": { "browseId": "UCpost123" } },
                                                "authorThumbnail": { "thumbnails": [{ "url": "https://yt3.ggpht.com/p.jpg" }] },
                                                "publishedTimeText": { "runs": [{ "text": "5 hours ago" }] },
                                                "contentText": { "runs": [{ "text": "Hello " }, { "text": "world!" }] },
                                                "voteCount": { "simpleText": "420" },
                                                "actionButtons": {
                                                    "commentActionButtonsRenderer": {
                                                        "replyButton": {
                                                            "buttonRenderer": { "text": { "simpleText": "17" } }
                                                        }
                                                    }
                                                },
                                                "backstageAttachment": {
                                                    "pollRenderer": {
                                                        "choices": [
                                                            { "text": { "runs": [{ "text": "Option A" }] } },
                                                            { "text": { "runs": [{ "text": "Option B" }] } }
                                                        ]
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        {
                            "richSectionRenderer": {
                                "content": {
                                    "richShelfRenderer": {
                                        "contents": [{
                                            "continuationItemRenderer": {
                                                "continuationEndpoint": {
                                                    "continuationCommand": { "token": "INNER_SHELF_CONT" }
                                                }
                                            }
                                        }]
                                    }
                                }
                            }
                        },
                        {
                            "continuationItemRenderer": {
                                "continuationEndpoint": {
                                    "continuationCommand": { "token": "OUTER_PRIMARY_CONT" }
                                }
                            }
                        }
                    ]
                }
            }
        });

        let page = collect_items(&feed);
        assert_eq!(page.continuation.as_deref(), Some("OUTER_PRIMARY_CONT"));
        assert_eq!(page.items.len(), 2);

        let v = page.items[0].as_video().unwrap();
        assert_eq!(v.id, "vc123456789");
        assert_eq!(v.title, "Card Video");
        assert_eq!(v.channel_name, "Card Author");
        assert_eq!(v.channel_id.as_deref(), Some("UCcard123"));
        assert_eq!(v.duration_secs, Some(260));
        assert_eq!(v.views_text.as_deref(), Some("12K views"));
        assert_eq!(v.published_text.as_deref(), Some("2 days ago"));
        assert_eq!(v.channel_avatar.as_deref(), Some("https://yt3.ggpht.com/av.jpg"));

        match &page.items[1] {
            Item::Post(p) => {
                assert_eq!(p.id, "UgxPost123");
                assert_eq!(p.author, "Creator");
                assert_eq!(p.author_id.as_deref(), Some("UCpost123"));
                assert_eq!(p.published_text.as_deref(), Some("5 hours ago"));
                assert_eq!(p.content, "Hello world!");
                assert_eq!(p.likes_text.as_deref(), Some("420"));
                assert_eq!(p.comments_text.as_deref(), Some("17"));
                assert_eq!(p.poll_options, vec!["Option A", "Option B"]);
                assert_eq!(
                    p.poll_choices
                        .iter()
                        .map(|c| c.text.as_str())
                        .collect::<Vec<_>>(),
                    vec!["Option A", "Option B"]
                );
            }
            other => panic!("expected Post, got {other:?}"),
        }
    }

    #[test]
    fn jsonp_suggestions_parse() {
        let t = r#"window.google.ac.h(["lofi",[["lofi",0,[512]],["lofi girl",0,[512,433]]],{"k":1}])"#;
        assert_eq!(
            parse_suggestions_jsonp(t).unwrap(),
            vec!["lofi", "lofi girl"]
        );
    }

    #[test]
    fn watch_next_extracts_like_sub_and_comment_params() {
        let raw = json!({
            "contents": {
                "twoColumnWatchNextResults": {
                    "results": {
                        "results": {
                            "contents": [
                                {
                                    "videoPrimaryInfoRenderer": {
                                        "title": { "simpleText": "Demo" },
                                        "videoActions": {
                                            "menuRenderer": {
                                                "topLevelButtons": [{
                                                    "segmentedLikeDislikeButtonViewModel": {
                                                        "likeButtonViewModel": {
                                                            "likeButtonViewModel": {
                                                                "likeStatusEntityKey": "like_key_1",
                                                                "toggleButtonViewModel": {
                                                                    "toggleButtonViewModel": {
                                                                        "defaultButtonViewModel": {
                                                                            "buttonViewModel": { "title": "10K" }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }]
                                            }
                                        }
                                    }
                                },
                                {
                                    "videoSecondaryInfoRenderer": {
                                        "subscribeButton": {
                                            "subscribeButtonViewModel": {
                                                "subscribeButtonContent": {
                                                    "subscribeState": { "subscribed": true }
                                                }
                                            }
                                        }
                                    }
                                },
                                {
                                    "itemSectionRenderer": {
                                        "sectionIdentifier": "comment-item-section",
                                        "contents": [{
                                            "commentsSimpleboxRenderer": {
                                                "submitButton": {
                                                    "buttonRenderer": {
                                                        "serviceEndpoint": {
                                                            "createCommentEndpoint": {
                                                                "createCommentParams": "server_params_xyz"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }]
                                    }
                                }
                            ]
                        }
                    }
                }
            },
            "frameworkUpdates": {
                "entityBatchUpdate": {
                    "mutations": [{
                        "entityKey": "like_key_1",
                        "payload": {
                            "likeStatusEntityPayload": { "likeStatus": "LIKE" }
                        }
                    }]
                }
            }
        });
        let info = parse_watch_next("dQw4w9WgXcQ", &raw);
        assert_eq!(info.likes_text.as_deref(), Some("10K"));
        assert_eq!(info.like_status, 1);
        assert!(info.is_subscribed);
        assert_eq!(info.create_comment_params.as_deref(), Some("server_params_xyz"));
    }

    #[test]
    fn comments_extract_toolbar_state_and_action_tokens() {
        let raw = json!({
            "onResponseReceivedEndpoints": [{
                "reloadContinuationItemsCommand": {
                    "continuationItems": [{
                        "commentThreadRenderer": {
                            "commentViewModel": {
                                "commentViewModel": {
                                    "commentId": "c1",
                                    "commentKey": "ck1",
                                    "toolbarStateKey": "ts1",
                                    "toolbarSurfaceKey": "sf1"
                                }
                            }
                        }
                    }]
                }
            }],
            "frameworkUpdates": {
                "entityBatchUpdate": {
                    "mutations": [
                        {
                            "entityKey": "ck1",
                            "payload": {
                                "commentEntityPayload": {
                                    "properties": {
                                        "commentId": "c1",
                                        "content": { "content": "Nice!" },
                                        "publishedTime": "1h ago"
                                    },
                                    "author": { "displayName": "Alice" },
                                    "toolbar": {
                                        "likeCountNotliked": "4",
                                        "likeCountLiked": "5",
                                        "replyCount": "1"
                                    }
                                }
                            }
                        },
                        {
                            "entityKey": "ts1",
                            "payload": {
                                "engagementToolbarStateEntityPayload": {
                                    "heartState": "TOOLBAR_HEART_STATE_HEARTED",
                                    "likeState": "TOOLBAR_LIKE_STATE_LIKED"
                                }
                            }
                        },
                        {
                            "entityKey": "sf1",
                            "payload": {
                                "engagementToolbarSurfaceEntityPayload": {
                                    "likeCommand": { "innertubeCommand": { "performCommentActionEndpoint": { "action": "act_like" } } },
                                    "unlikeCommand": { "innertubeCommand": { "performCommentActionEndpoint": { "action": "act_unlike" } } },
                                    "dislikeCommand": { "innertubeCommand": { "performCommentActionEndpoint": { "action": "act_dislike" } } },
                                    "undislikeCommand": { "innertubeCommand": { "performCommentActionEndpoint": { "action": "act_undislike" } } },
                                    "replyCommand": {
                                        "createCommentReplyDialogCommand": {
                                            "dialog": {
                                                "commentReplyDialogRenderer": {
                                                    "replyButton": {
                                                        "buttonRenderer": {
                                                            "serviceEndpoint": {
                                                                "createCommentReplyEndpoint": {
                                                                    "createReplyParams": "reply_p_1"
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
                    ]
                }
            }
        });
        let page = parse_comments(&raw);
        assert_eq!(page.comments.len(), 1);
        let c = &page.comments[0];
        assert!(c.hearted);
        assert!(c.is_liked);
        assert_eq!(c.likes, "5");
        assert!(!c.is_disliked);
        assert_eq!(c.like_token.as_deref(), Some("act_like"));
        assert_eq!(c.unlike_token.as_deref(), Some("act_unlike"));
        assert_eq!(c.dislike_token.as_deref(), Some("act_dislike"));
        assert_eq!(c.undislike_token.as_deref(), Some("act_undislike"));
        assert_eq!(c.reply_params.as_deref(), Some("reply_p_1"));
    }

    #[test]
    fn playlist_video_captures_set_video_id() {
        let raw = json!({
            "playlistVideoRenderer": {
                "videoId": "vid12345678",
                "setVideoId": "SET_ABC_123",
                "title": { "runs": [{ "text": "Song" }] }
            }
        });
        let page = collect_items(&raw);
        let v = page.items[0].as_video().unwrap();
        assert_eq!(v.set_video_id.as_deref(), Some("SET_ABC_123"));
    }

    #[test]
    fn parses_verified_badges_across_renderers() {
        let vr = json!({
            "videoId": "v_ver_00001",
            "title": { "simpleText": "Verified Video" },
            "ownerText": { "runs": [{ "text": "Creator" }] },
            "ownerBadges": [{
                "metadataBadgeRenderer": {
                    "style": "BADGE_STYLE_TYPE_VERIFIED",
                    "icon": { "iconType": "CHECK_CIRCLE_THICK" },
                    "tooltip": "Verified"
                }
            }]
        });
        assert!(parse_video_renderer(&vr).unwrap().is_verified);

        let vr_plain = json!({
            "videoId": "v_plain_001",
            "title": { "simpleText": "Plain Video" },
            "ownerText": { "runs": [{ "text": "Normal" }] },
            "badges": [{
                "metadataBadgeRenderer": {
                    "style": "BADGE_STYLE_TYPE_SIMPLE",
                    "label": "4K"
                }
            }]
        });
        assert!(!parse_video_renderer(&vr_plain).unwrap().is_verified);

        let vc = json!({
            "videoId": "v_card_0001",
            "title": { "simpleText": "Artist Card" },
            "ownerBadges": [{
                "metadataBadgeRenderer": {
                    "style": "BADGE_STYLE_TYPE_VERIFIED_ARTIST",
                    "tooltip": "Official Artist Channel"
                }
            }]
        });
        assert!(parse_video_card(&vc).unwrap().is_verified);

        let lk = json!({
            "contentId": "v_lockup_01",
            "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "metadata": {
                "lockupMetadataViewModel": {
                    "title": { "content": "Lockup Video" },
                    "metadata": {
                        "contentMetadataViewModel": {
                            "metadataRows": [{
                                "metadataParts": [{
                                    "text": {
                                        "content": "Verified Channel",
                                        "attachmentRuns": [{
                                            "element": {
                                                "type": {
                                                    "imageType": {
                                                        "image": {
                                                            "sources": [{
                                                                "clientResource": {
                                                                    "imageName": "CHECK_CIRCLE_FILLED"
                                                                }
                                                            }]
                                                        }
                                                    }
                                                }
                                            }
                                        }]
                                    }
                                }]
                            }]
                        }
                    }
                }
            }
        });
        let Item::Video(lk_v) = parse_lockup(&lk).unwrap() else {
            panic!("expected video");
        };
        assert!(lk_v.is_verified);

        let ch = json!({
            "channelId": "UCver123",
            "title": { "simpleText": "Verified Channel" },
            "ownerBadges": [{
                "metadataBadgeRenderer": {
                    "style": "BADGE_STYLE_TYPE_VERIFIED",
                    "tooltip": "Verified"
                }
            }]
        });
        assert!(parse_channel_renderer(&ch).unwrap().is_verified);
    }

    #[test]
    fn playlist_wl_is_editable_only_with_web_auth_and_ll_never() {
        let empty = json!({});
        assert!(is_playlist_editable("WL", &empty, true));
        assert!(!is_playlist_editable("WL", &empty, false));
        assert!(!is_playlist_editable("LL", &empty, true));
        assert!(!is_playlist_editable("LL", &empty, false));

        let editable_pl = json!({
            "contents": { "playlistVideoListRenderer": { "isEditable": true } }
        });
        assert!(is_playlist_editable("PLabc", &editable_pl, true));
        assert!(!is_playlist_editable("PLabc", &editable_pl, false));
    }

    #[test]
    fn watch_next_scopes_comments_sort_and_parses_live_chat_tokens() {
        let raw = json!({
            "engagementPanels": [
                {
                    "engagementPanelSectionListRenderer": {
                        "panelIdentifier": "engagement-panel-live-chat",
                        "header": {
                            "sortFilterSubMenuRenderer": {
                                "subMenuItems": [
                                    { "serviceEndpoint": { "continuationCommand": { "token": "chat_top_wrong" } } },
                                    { "serviceEndpoint": { "continuationCommand": { "token": "chat_all_wrong" } } }
                                ]
                            }
                        }
                    }
                },
                {
                    "engagementPanelSectionListRenderer": {
                        "panelIdentifier": "engagement-panel-comments-section",
                        "header": {
                            "sortFilterSubMenuRenderer": {
                                "subMenuItems": [
                                    { "serviceEndpoint": { "continuationCommand": { "token": "cmt_top" } } },
                                    { "serviceEndpoint": { "continuationCommand": { "token": "cmt_new" } } }
                                ]
                            }
                        }
                    }
                }
            ],
            "contents": {
                "twoColumnWatchNextResults": {
                    "conversationBar": {
                        "liveChatRenderer": {
                            "isReplay": true,
                            "continuations": [{
                                "liveChatReplayContinuationData": { "continuation": "replay_fallback" }
                            }],
                            "header": {
                                "liveChatHeaderRenderer": {
                                    "viewSelector": {
                                        "sortFilterSubMenuRenderer": {
                                            "subMenuItems": [
                                                { "continuation": { "reloadContinuationData": { "continuation": "real_top_chat" } } },
                                                { "continuation": { "reloadContinuationData": { "continuation": "real_live_chat" } } }
                                            ]
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let info = parse_watch_next("vid123", &raw);
        assert_eq!(
            info.comments_sort,
            (Some("cmt_top".into()), Some("cmt_new".into()))
        );
        assert_eq!(
            info.live_chat,
            Some(("real_top_chat".into(), "real_live_chat".into()))
        );
    }

    #[test]
    fn explore_categories_contains_valid_channels() {
        let cats = explore_categories();
        assert!(!cats.is_empty());
        assert!(cats.iter().all(|(_, id)| id.starts_with("UC")));
    }

    #[test]
    fn backfill_items_channel_meta_populates_missing_fields() {
        let mut items = vec![Item::Video(VideoItem {
            id: "v1".into(),
            title: "T".into(),
            ..Default::default()
        })];
        let info = ChannelItem {
            id: "UC123".into(),
            name: "Chan".into(),
            avatar: Some("https://img.example/a.jpg".into()),
            is_verified: true,
            ..Default::default()
        };
        backfill_items_channel_meta(&mut items, &info);
        let v = items[0].as_video().unwrap();
        assert_eq!(v.channel_name, "Chan");
        assert_eq!(v.channel_id.as_deref(), Some("UC123"));
        assert_eq!(v.channel_avatar.as_deref(), Some("https://img.example/a.jpg"));
        assert!(v.is_verified);
    }

    #[test]
    fn extracts_moving_thumbnail_preview_thumb() {
        let vr = json!({
            "videoId": "vid_mov_001",
            "title": { "simpleText": "Moving" },
            "richThumbnail": {
                "movingThumbnailRenderer": {
                    "movingThumbnailDetails": {
                        "thumbnails": [{ "url": "//i.ytimg.com/an_webp/vid_mov_001/mqdefault_6s.webp" }]
                    }
                }
            }
        });
        assert_eq!(
            parse_video_renderer(&vr).unwrap().preview_thumb.as_deref(),
            Some("https://i.ytimg.com/an_webp/vid_mov_001/mqdefault_6s.webp")
        );

        let vc = json!({
            "videoId": "vid_mov_002",
            "title": { "simpleText": "Card Moving" },
            "richThumbnail": {
                "movingThumbnailRenderer": {
                    "movingThumbnailDetails": {
                        "thumbnails": [{ "url": "https://i.ytimg.com/an_webp/vid_mov_002/mqdefault_6s.webp" }]
                    }
                }
            }
        });
        assert_eq!(
            parse_video_card(&vc).unwrap().preview_thumb.as_deref(),
            Some("https://i.ytimg.com/an_webp/vid_mov_002/mqdefault_6s.webp")
        );

        let lk = json!({
            "contentId": "vid_mov_003",
            "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "contentImage": {
                "thumbnailViewModel": {
                    "movingThumbnailRenderer": {
                        "movingThumbnailDetails": {
                            "thumbnails": [{ "url": "https://i.ytimg.com/an_webp/vid_mov_003/mqdefault_6s.webp" }]
                        }
                    }
                }
            },
            "metadata": {
                "lockupMetadataViewModel": {
                    "title": { "content": "Lockup Moving" }
                }
            }
        });
        let Item::Video(lk_v) = parse_lockup(&lk).unwrap() else {
            panic!("expected video");
        };
        assert_eq!(
            lk_v.preview_thumb.as_deref(),
            Some("https://i.ytimg.com/an_webp/vid_mov_003/mqdefault_6s.webp")
        );
    }

    #[test]
    fn parses_playlist_privacy_variants() {
        let legacy = json!({
            "header": {
                "playlistHeaderRenderer": {
                    "privacy": "UNLISTED"
                }
            }
        });
        assert_eq!(parse_playlist_privacy(&legacy), Some(PlaylistPrivacy::Unlisted));

        let modern = json!({
            "header": {
                "pageHeaderRenderer": {
                    "content": {
                        "pageHeaderViewModel": {
                            "metadata": {
                                "contentMetadataViewModel": {
                                    "metadataRows": [{
                                        "metadataParts": [{ "text": { "content": "Private" } }]
                                    }]
                                }
                            }
                        }
                    }
                }
            }
        });
        assert_eq!(parse_playlist_privacy(&modern), Some(PlaylistPrivacy::Private));
    }

    #[test]
    fn parses_channel_home_shelves() {
        let content = json!({
            "sectionListRenderer": {
                "contents": [
                    {
                        "itemSectionRenderer": {
                            "contents": [{
                                "shelfRenderer": {
                                    "title": { "runs": [{ "text": "Uploads" }] },
                                    "content": {
                                        "horizontalListRenderer": {
                                            "items": [{
                                                "gridVideoRenderer": {
                                                    "videoId": "v_shelf_001",
                                                    "title": { "simpleText": "Upload 1" }
                                                }
                                            }]
                                        }
                                    }
                                }
                            }]
                        }
                    },
                    {
                        "richSectionRenderer": {
                            "content": {
                                "richShelfRenderer": {
                                    "title": { "simpleText": "Popular" },
                                    "contents": [{
                                        "richItemRenderer": {
                                            "content": {
                                                "videoRenderer": {
                                                    "videoId": "v_shelf_002",
                                                    "title": { "simpleText": "Hit 1" }
                                                }
                                            }
                                        }
                                    }]
                                }
                            }
                        }
                    }
                ]
            }
        });
        let shelves = parse_channel_shelves(&content);
        assert_eq!(shelves.len(), 2);
        assert_eq!(shelves[0].title, "Uploads");
        assert_eq!(shelves[0].items[0].as_video().unwrap().id, "v_shelf_001");
        assert_eq!(shelves[1].title, "Popular");
        assert_eq!(shelves[1].items[0].as_video().unwrap().id, "v_shelf_002");
    }

    #[test]
    fn parses_rich_community_post_poll_attachments_and_actions() {
        let raw = json!({
            "backstagePostThreadRenderer": {
                "post": {
                    "backstagePostRenderer": {
                        "postId": "UgxRichPost1",
                        "authorText": { "simpleText": "Maker" },
                        "contentText": { "simpleText": "Vote & watch" },
                        "actionButtons": {
                            "commentActionButtonsRenderer": {
                                "likeButton": {
                                    "toggleButtonRenderer": {
                                        "isToggled": true,
                                        "defaultServiceEndpoint": {
                                            "performCommentActionEndpoint": { "action": "post_like_tok" }
                                        },
                                        "toggledServiceEndpoint": {
                                            "performCommentActionEndpoint": { "action": "post_unlike_tok" }
                                        }
                                    }
                                },
                                "replyButton": {
                                    "buttonRenderer": {
                                        "text": { "simpleText": "42" },
                                        "navigationEndpoint": {
                                            "continuationCommand": { "token": "post_comments_cont" }
                                        }
                                    }
                                }
                            }
                        },
                        "backstageAttachment": {
                            "pollRenderer": {
                                "totalVotes": { "simpleText": "1.2K votes" },
                                "choices": [
                                    {
                                        "text": { "simpleText": "Rust" },
                                        "selected": true,
                                        "voteRatioIfSelected": 0.75,
                                        "votePercentageIfSelected": { "simpleText": "75%" },
                                        "selectServiceEndpoint": {
                                            "performCommentActionEndpoint": { "action": "vote_rust" }
                                        },
                                        "deselectServiceEndpoint": {
                                            "performCommentActionEndpoint": { "action": "unvote_rust" }
                                        }
                                    },
                                    {
                                        "text": { "simpleText": "Go" },
                                        "selected": false,
                                        "voteRatioIfNotSelected": 0.25,
                                        "votePercentageIfNotSelected": { "simpleText": "25%" },
                                        "selectServiceEndpoint": {
                                            "performCommentActionEndpoint": { "action": "vote_go" }
                                        }
                                    }
                                ]
                            },
                            "videoRenderer": {
                                "videoId": "attVid12345",
                                "title": { "simpleText": "Attached Video" }
                            },
                            "playlistRenderer": {
                                "playlistId": "PLatt123",
                                "title": { "simpleText": "Attached Playlist" }
                            }
                        }
                    }
                }
            }
        });

        let page = collect_items(&raw);
        assert_eq!(page.items.len(), 1);
        let Item::Post(p) = &page.items[0] else {
            panic!("expected Post");
        };
        assert!(p.is_liked);
        assert_eq!(p.like_token.as_deref(), Some("post_like_tok"));
        assert_eq!(p.unlike_token.as_deref(), Some("post_unlike_tok"));
        assert_eq!(p.comments_token.as_deref(), Some("post_comments_cont"));
        assert_eq!(p.poll_total_votes.as_deref(), Some("1.2K votes"));
        assert_eq!(p.poll_options, vec!["Rust", "Go"]);
        assert_eq!(p.poll_choices.len(), 2);
        assert!(p.poll_choices[0].selected);
        assert_eq!(p.poll_choices[0].vote_ratio, Some(0.75));
        assert_eq!(p.poll_choices[0].votes_text.as_deref(), Some("75%"));
        assert_eq!(p.poll_choices[0].vote_params.as_deref(), Some("unvote_rust"));
        assert!(!p.poll_choices[1].selected);
        assert_eq!(p.poll_choices[1].vote_ratio, Some(0.25));
        assert_eq!(p.poll_choices[1].votes_text.as_deref(), Some("25%"));
        assert_eq!(p.poll_choices[1].vote_params.as_deref(), Some("vote_go"));
        assert_eq!(p.attached_video.as_ref().unwrap().id, "attVid12345");
        assert_eq!(p.attached_playlist.as_ref().unwrap().id, "PLatt123");
    }

    #[test]
    fn parses_live_chat_runs_and_send_params() {
        let raw = json!({
            "continuationContents": {
                "liveChatContinuation": {
                    "actions": [{
                        "addChatItemAction": {
                            "item": {
                                "liveChatTextMessageRenderer": {
                                    "id": "m1",
                                    "authorName": { "simpleText": "Viewer" },
                                    "message": {
                                        "runs": [
                                            { "text": "Hello " },
                                            {
                                                "emoji": {
                                                    "emojiId": "UCx/emote1",
                                                    "isCustomEmoji": true,
                                                    "shortcuts": [":pog:"],
                                                    "image": {
                                                        "thumbnails": [{ "url": "//yt3.ggpht.com/emote.png" }],
                                                        "accessibility": { "accessibilityData": { "label": "pog" } }
                                                    }
                                                }
                                            }
                                        ]
                                    }
                                }
                            }
                        }
                    }],
                    "continuations": [{
                        "invalidationContinuationData": {
                            "continuation": "next_chat_tok",
                            "timeoutMs": 3000
                        }
                    }],
                    "actionPanel": {
                        "liveChatMessageInputRenderer": {
                            "sendButton": {
                                "buttonRenderer": {
                                    "serviceEndpoint": {
                                        "sendLiveChatMessageEndpoint": {
                                            "params": "SERVER_SEND_PARAMS_XYZ"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let batch = parse_live_chat_response(&raw).unwrap();
        assert_eq!(batch.send_params.as_deref(), Some("SERVER_SEND_PARAMS_XYZ"));
        assert_eq!(batch.next.as_deref(), Some("next_chat_tok"));
        assert_eq!(batch.timeout_ms, 3000);
        assert_eq!(batch.messages.len(), 1);
        let msg = &batch.messages[0];
        assert_eq!(msg.text, "Hello :pog:");
        assert_eq!(msg.runs.len(), 2);
        assert_eq!(msg.runs[0].text.as_deref(), Some("Hello "));
        assert_eq!(
            msg.runs[1].emoji_url.as_deref(),
            Some("https://yt3.ggpht.com/emote.png")
        );
        assert_eq!(msg.runs[1].emoji_alt.as_deref(), Some(":pog:"));
    }

    #[tokio::test]
    #[ignore]
    async fn live_search_explore_watch_comments() {
        let client = YtClient::new(Default::default()).unwrap();
        let search = client.search("rust programming", &SearchFilter::default()).await.unwrap();
        assert!(search.items.len() > 5);

        let explore = client.explore(explore_categories()[0].1).await.unwrap();
        assert!(!explore.items.is_empty());

        let watch = client.watch_next("dQw4w9WgXcQ", None).await.unwrap();
        assert!(!watch.title.is_empty());
        assert!(watch.related.len() > 3);

        let tok = watch.comments_token.expect("comments token missing");
        let cmts = client.comments(&tok).await.unwrap();
        assert!(cmts.comments.len() > 5);
    }

    #[test]
    fn search_continuation_walks_on_response_received_commands() {
        let raw = json!({
            "onResponseReceivedCommands": [{
                "appendContinuationItemsAction": {
                    "continuationItems": [
                        {
                            "itemSectionRenderer": {
                                "contents": [{
                                    "videoRenderer": {
                                        "videoId": "contVid0001",
                                        "title": { "simpleText": "Continued Video" }
                                    }
                                }]
                            }
                        },
                        {
                            "continuationItemRenderer": {
                                "continuationEndpoint": {
                                    "continuationCommand": { "token": "next_search_tok" }
                                }
                            }
                        }
                    ]
                }
            }]
        });
        let page = collect_items(&raw);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].as_video().unwrap().id, "contVid0001");
        assert_eq!(page.continuation.as_deref(), Some("next_search_tok"));
    }

    #[test]
    fn search_extracts_spelling_correction() {
        let showing = json!({
            "contents": {
                "twoColumnSearchResultsRenderer": {
                    "primaryContents": {
                        "sectionListRenderer": {
                            "contents": [{
                                "itemSectionRenderer": {
                                    "contents": [{
                                        "showingResultsForRenderer": {
                                            "correctedQuery": { "runs": [{ "text": "doobydobap" }] }
                                        }
                                    }]
                                }
                            }]
                        }
                    }
                }
            }
        });
        assert_eq!(
            collect_items(&showing).spelling_correction.as_deref(),
            Some("doobydobap")
        );

        let dym = json!({
            "itemSectionRenderer": {
                "contents": [{
                    "didYouMeanRenderer": {
                        "correctedQuery": { "simpleText": "rust language" }
                    }
                }]
            }
        });
        assert_eq!(
            collect_items(&dym).spelling_correction.as_deref(),
            Some("rust language")
        );
    }

    #[test]
    fn normalizes_bare_handle_for_resolve_url() {
        assert_eq!(
            normalize_resolve_url("  @RustLang  "),
            "https://www.youtube.com/@RustLang"
        );
        assert_eq!(
            normalize_resolve_url("https://www.youtube.com/@RustLang"),
            "https://www.youtube.com/@RustLang"
        );
        assert_eq!(normalize_resolve_url("@not handle"), "@not handle");
    }

    #[test]
    fn parses_subscription_notification_preferences_and_live_chat_replay() {
        let raw = json!({
            "contents": {
                "twoColumnWatchNextResults": {
                    "results": {
                        "results": {
                            "contents": [{
                                "videoSecondaryInfoRenderer": {
                                    "subscribeButton": {
                                        "subscribeButtonRenderer": {
                                            "subscribed": true,
                                            "notificationPreferenceButton": {
                                                "subscriptionNotificationToggleButtonRenderer": {
                                                    "currentStateId": 3,
                                                    "states": [
                                                        {
                                                            "stateId": 2,
                                                            "state": { "buttonRenderer": { "icon": { "iconType": "NOTIFICATIONS_ACTIVE" } } }
                                                        },
                                                        {
                                                            "stateId": 3,
                                                            "state": { "buttonRenderer": { "icon": { "iconType": "NOTIFICATIONS_NONE" } } }
                                                        }
                                                    ],
                                                    "command": {
                                                        "commandExecutorCommand": {
                                                            "commands": [{
                                                                "openPopupAction": {
                                                                    "popup": {
                                                                        "menuPopupRenderer": {
                                                                            "items": [
                                                                                {
                                                                                    "menuServiceItemRenderer": {
                                                                                        "text": { "simpleText": "All" },
                                                                                        "icon": { "iconType": "NOTIFICATIONS_ACTIVE" },
                                                                                        "serviceEndpoint": {
                                                                                            "modifyChannelNotificationPreferenceEndpoint": { "params": "p_all" }
                                                                                        }
                                                                                    }
                                                                                },
                                                                                {
                                                                                    "menuServiceItemRenderer": {
                                                                                        "text": { "simpleText": "Personalized" },
                                                                                        "icon": { "iconType": "NOTIFICATIONS_NONE" },
                                                                                        "serviceEndpoint": {
                                                                                            "modifyChannelNotificationPreferenceEndpoint": { "params": "p_pers" }
                                                                                        }
                                                                                    }
                                                                                },
                                                                                {
                                                                                    "menuServiceItemRenderer": {
                                                                                        "text": { "simpleText": "None" },
                                                                                        "icon": { "iconType": "NOTIFICATIONS_OFF" },
                                                                                        "serviceEndpoint": {
                                                                                            "modifyChannelNotificationPreferenceEndpoint": { "params": "p_none" }
                                                                                        }
                                                                                    }
                                                                                }
                                                                            ]
                                                                        }
                                                                    }
                                                                }
                                                            }]
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }]
                        }
                    },
                    "conversationBar": {
                        "liveChatRenderer": {
                            "isReplay": true,
                            "continuations": [{
                                "liveChatReplayContinuationData": { "continuation": "replay_tok_1" }
                            }]
                        }
                    }
                }
            }
        });
        let info = parse_watch_next("vid123", &raw);
        assert_eq!(
            info.notification_pref,
            Some(ChannelNotificationPref::Personalized)
        );
        assert_eq!(info.notification_pref_all_params.as_deref(), Some("p_all"));
        assert_eq!(
            info.notification_pref_personalized_params.as_deref(),
            Some("p_pers")
        );
        assert_eq!(
            info.notification_pref_none_params.as_deref(),
            Some("p_none")
        );
        assert!(info.live_chat_is_replay);
        assert!(info.live_chat.is_some());

        let replay_batch = parse_live_chat_response(&json!({
            "continuationContents": {
                "liveChatContinuation": {
                    "actions": [{
                        "replayChatItemAction": {
                            "actions": [{
                                "addChatItemAction": {
                                    "item": {
                                        "liveChatTextMessageRenderer": {
                                            "id": "r1",
                                            "authorName": { "simpleText": "Bob" },
                                            "message": { "simpleText": "Replay msg" }
                                        }
                                    }
                                }
                            }]
                        }
                    }],
                    "continuations": [{
                        "liveChatReplayContinuationData": {
                            "continuation": "next_replay_tok"
                        }
                    }]
                }
            }
        }))
        .unwrap();
        assert!(replay_batch.is_replay);
        assert_eq!(replay_batch.messages.len(), 1);
        assert_eq!(replay_batch.messages[0].text, "Replay msg");
        assert_eq!(replay_batch.next.as_deref(), Some("next_replay_tok"));
    }

    #[test]
    fn parses_legacy_comment_renderer_and_edit_delete_tokens() {
        let action_menu = json!({
            "menuRenderer": {
                "items": [
                    {
                        "menuNavigationItemRenderer": {
                            "text": { "simpleText": "Edit" },
                            "icon": { "iconType": "EDIT" },
                            "navigationEndpoint": {
                                "updateCommentDialogEndpoint": {
                                    "dialog": {
                                        "commentDialogRenderer": {
                                            "submitButton": {
                                                "buttonRenderer": {
                                                    "serviceEndpoint": {
                                                        "updateCommentEndpoint": { "updateCommentParams": "upd_p_1" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    {
                        "menuServiceItemRenderer": {
                            "text": { "simpleText": "Delete" },
                            "icon": { "iconType": "DELETE" },
                            "serviceEndpoint": {
                                "performCommentActionEndpoint": { "action": "del_tok_1" }
                            }
                        }
                    }
                ]
            }
        });
        let action_buttons = json!({
            "commentActionButtonsRenderer": {
                "creatorHeart": { "creatorHeartRenderer": { "isHearted": true } },
                "likeButton": {
                    "toggleButtonRenderer": {
                        "defaultServiceEndpoint": { "performCommentActionEndpoint": { "action": "l_tok" } },
                        "toggledServiceEndpoint": { "performCommentActionEndpoint": { "action": "ul_tok" } }
                    }
                },
                "replyButton": {
                    "buttonRenderer": {
                        "navigationEndpoint": {
                            "createCommentReplyDialogEndpoint": {
                                "dialog": {
                                    "commentReplyDialogRenderer": {
                                        "replyButton": {
                                            "buttonRenderer": {
                                                "serviceEndpoint": {
                                                    "createCommentReplyEndpoint": { "createReplyParams": "rep_p" }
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
        });
        let raw = json!({
            "onResponseReceivedEndpoints": [{
                "reloadContinuationItemsCommand": {
                    "continuationItems": [{
                        "commentThreadRenderer": {
                            "renderingPriority": "RENDERING_PRIORITY_PINNED_COMMENT",
                            "comment": {
                                "commentRenderer": {
                                    "commentId": "c_leg_1",
                                    "authorText": { "simpleText": "OwnerUser" },
                                    "authorEndpoint": { "browseEndpoint": { "browseId": "UCown" } },
                                    "authorThumbnail": { "thumbnails": [{ "url": "https://yt3.ggpht.com/a.jpg" }] },
                                    "contentText": { "runs": [{ "text": "My comment" }] },
                                    "publishedTimeText": { "simpleText": "2m ago" },
                                    "voteCount": { "simpleText": "12" },
                                    "replyCount": 3,
                                    "authorIsChannelOwner": true,
                                    "authorCommentBadge": {
                                        "authorCommentBadgeRenderer": {
                                            "icon": { "iconType": "CHECK" }
                                        }
                                    },
                                    "voteStatus": "LIKE",
                                    "actionButtons": action_buttons,
                                    "actionMenu": action_menu
                                }
                            },
                            "replies": {
                                "commentRepliesRenderer": {
                                    "contents": [{
                                        "continuationItemRenderer": {
                                            "continuationEndpoint": {
                                                "continuationCommand": { "token": "rep_cont_1" }
                                            }
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }]
        });
        let page = parse_comments(&raw);
        assert_eq!(page.comments.len(), 1);
        let c = &page.comments[0];
        assert_eq!(c.id, "c_leg_1");
        assert_eq!(c.author, "OwnerUser");
        assert_eq!(c.author_id.as_deref(), Some("UCown"));
        assert_eq!(c.text, "My comment");
        assert_eq!(c.likes, "12");
        assert_eq!(c.reply_count, "3");
        assert_eq!(c.replies_token.as_deref(), Some("rep_cont_1"));
        assert!(c.is_creator);
        assert!(c.is_verified);
        assert!(c.is_pinned);
        assert!(c.hearted);
        assert!(c.is_liked);
        assert!(!c.is_disliked);
        assert_eq!(c.like_token.as_deref(), Some("l_tok"));
        assert_eq!(c.unlike_token.as_deref(), Some("ul_tok"));
        assert_eq!(c.reply_params.as_deref(), Some("rep_p"));
        assert!(c.is_owner);
        assert_eq!(c.edit_params.as_deref(), Some("upd_p_1"));
        assert_eq!(c.delete_token.as_deref(), Some("del_tok_1"));
    }

    #[test]
    fn post_comments_browse_endpoint_produces_browse_continuation() {
        let raw = json!({
            "backstagePostRenderer": {
                "postId": "UgkxPostABC",
                "authorText": { "simpleText": "Author" },
                "authorEndpoint": { "browseEndpoint": { "browseId": "UCchanXYZ" } },
                "contentText": { "simpleText": "Post body" },
                "actionButtons": {
                    "commentActionButtonsRenderer": {
                        "replyButton": {
                            "buttonRenderer": {
                                "text": { "simpleText": "5" },
                                "navigationEndpoint": {
                                    "browseEndpoint": {
                                        "browseId": "FEpost_detail",
                                        "canonicalBaseUrl": "/post/UgkxPostABC"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let page = collect_items(&raw);
        let Item::Post(p) = &page.items[0] else {
            panic!("expected Post");
        };
        let tok = p.comments_token.as_deref().expect("missing post comments token");
        assert!(is_post_comments_continuation(tok));
        assert!(!is_post_comments_continuation("regular_next_comment_token"));
    }

    #[test]
    fn parse_channel_audit_detects_terminated_and_nonexistent_alerts() {
        let nonexistent = json!({
            "header": {},
            "alerts": [{
                "alertRenderer": {
                    "type": "ERROR",
                    "text": { "simpleText": "This channel does not exist." }
                }
            }]
        });
        let a1 = parse_channel_audit("UCmissing", &nonexistent);
        assert_eq!(
            a1.health,
            ChannelHealth::BannedOrDeleted {
                reason: "This channel does not exist.".into()
            }
        );

        let terminated = json!({
            "alerts": [{
                "alertWithButtonRenderer": {
                    "type": "ERROR",
                    "text": { "runs": [{ "text": "This account has been terminated." }] }
                }
            }]
        });
        let a2 = parse_channel_audit("UCbanned", &terminated);
        assert_eq!(
            a2.health,
            ChannelHealth::BannedOrDeleted {
                reason: "This account has been terminated.".into()
            }
        );
    }

    #[test]
    fn parse_channel_audit_extracts_active_channel_latest_upload_and_count() {
        let active = json!({
            "metadata": {
                "channelMetadataRenderer": {
                    "externalId": "UCactive1",
                    "title": "Active Channel",
                    "avatar": { "thumbnails": [{ "url": "https://yt3.ggpht.com/av.jpg" }] }
                }
            },
            "contents": {
                "twoColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "title": "Videos",
                            "selected": true,
                            "content": {
                                "richGridRenderer": {
                                    "contents": [
                                        {
                                            "richItemRenderer": {
                                                "content": {
                                                    "videoRenderer": {
                                                        "videoId": "vid_old_011",
                                                        "title": { "simpleText": "Older" },
                                                        "publishedTimeText": { "simpleText": "2 years ago" }
                                                    }
                                                }
                                            }
                                        },
                                        {
                                            "richItemRenderer": {
                                                "content": {
                                                    "videoRenderer": {
                                                        "videoId": "vid_new_011",
                                                        "title": { "simpleText": "Newer" },
                                                        "publishedTimeText": { "simpleText": "3 days ago" }
                                                    }
                                                }
                                            }
                                        }
                                    ]
                                }
                            }
                        }
                    }]
                }
            }
        });
        let audit = parse_channel_audit("UCactive1", &active);
        assert_eq!(audit.health, ChannelHealth::Active);
        assert_eq!(audit.name.as_deref(), Some("Active Channel"));
        assert_eq!(audit.video_count_sample, 2);
        assert_eq!(audit.latest_upload_text.as_deref(), Some("3 days ago"));
        assert!(audit.latest_upload_ts.is_some());
    }

    #[test]
    fn parse_channel_audit_handles_empty_channel_without_marking_banned() {
        let empty_valid = json!({
            "metadata": {
                "channelMetadataRenderer": {
                    "externalId": "UCempty1",
                    "title": "Quiet Channel"
                }
            },
            "contents": {
                "twoColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "title": "Videos",
                            "selected": true,
                            "content": {}
                        }
                    }]
                }
            }
        });
        let a_valid = parse_channel_audit("UCempty1", &empty_valid);
        assert_eq!(a_valid.health, ChannelHealth::Active);
        assert_eq!(a_valid.video_count_sample, 0);
        assert_eq!(a_valid.latest_upload_ts, None);

        let empty_resp = json!({ "responseContext": {} });
        let a_fail = parse_channel_audit("UCerr1", &empty_resp);
        assert!(matches!(a_fail.health, ChannelHealth::CheckFailed { .. }));
    }

    #[test]
    fn parses_watched_percent_and_legacy_video_item_json() {
        let vr = json!({
            "videoId": "vid_res_042",
            "title": { "simpleText": "Resumed Video" },
            "thumbnailOverlays": [
                { "thumbnailOverlayTimeStatusRenderer": { "text": { "simpleText": "10:00" } } },
                { "thumbnailOverlayResumePlaybackRenderer": { "percentDurationWatched": 42 } }
            ]
        });
        assert_eq!(parse_video_renderer(&vr).unwrap().watched_percent, Some(42));

        let vr_clamped = json!({
            "videoId": "vid_res_150",
            "title": { "simpleText": "Clamped" },
            "thumbnailOverlays": [
                { "thumbnailOverlayResumePlaybackRenderer": { "percentDurationWatched": 150 } }
            ]
        });
        assert_eq!(
            parse_video_renderer(&vr_clamped).unwrap().watched_percent,
            Some(100)
        );

        let vr_negative = json!({
            "videoId": "vid_res_neg",
            "title": { "simpleText": "Negative" },
            "thumbnailOverlays": [
                { "thumbnailOverlayResumePlaybackRenderer": { "percentDurationWatched": -5 } }
            ]
        });
        assert_eq!(
            parse_video_renderer(&vr_negative).unwrap().watched_percent,
            None
        );

        let lk = json!({
            "contentId": "vid_lk_res1",
            "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "contentImage": {
                "thumbnailViewModel": {
                    "overlays": [{
                        "thumbnailBottomOverlayViewModel": {
                            "progressBar": {
                                "thumbnailOverlayProgressBarViewModel": {
                                    "startPercent": 64
                                }
                            }
                        }
                    }]
                }
            },
            "metadata": {
                "lockupMetadataViewModel": {
                    "title": { "content": "Lockup Resume" }
                }
            }
        });
        let Item::Video(lk_v) = parse_lockup(&lk).unwrap() else {
            panic!("expected video");
        };
        assert_eq!(lk_v.watched_percent, Some(64));

        let legacy_json = r#"{
            "id": "legacy1",
            "title": "Old Cached Video",
            "channel_name": "Chan",
            "channel_id": null,
            "channel_avatar": null,
            "thumbnail": "https://i.ytimg.com/vi/legacy1/hqdefault.jpg",
            "duration_text": null,
            "duration_secs": null,
            "views_text": null,
            "published_text": null,
            "published_ts": null,
            "description_snippet": null,
            "is_live": false,
            "is_short": false,
            "is_upcoming": false
        }"#;
        let deserialized: VideoItem = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(deserialized.id, "legacy1");
        assert_eq!(deserialized.watched_percent, None);
    }

    #[test]
    fn parses_mix_lockup_with_playlist_and_first_video_id() {
        let mix_direct = serde_json::json!({
            "contentId": "RDMMseed12345",
            "contentType": "LOCKUP_CONTENT_TYPE_PLAYLIST",
            "rendererContext": {
                "commandContext": {
                    "onTap": {
                        "innertubeCommand": {
                            "watchEndpoint": {
                                "videoId": "seed1234567",
                                "playlistId": "RDMMseed12345"
                            }
                        }
                    }
                }
            },
            "contentImage": {
                "collectionThumbnailViewModel": {
                    "primaryThumbnail": {
                        "thumbnailViewModel": {
                            "overlays": [{
                                "thumbnailOverlayBadgeViewModel": {
                                    "thumbnailBadges": [{
                                        "thumbnailBadgeViewModel": { "text": "Mix" }
                                    }]
                                }
                            }]
                        }
                    }
                }
            },
            "metadata": {
                "lockupMetadataViewModel": {
                    "title": { "content": "My Mix" }
                }
            }
        });
        let Item::Playlist(p1) = parse_lockup(&mix_direct).unwrap() else {
            panic!("expected playlist item");
        };
        assert_eq!(p1.id, "RDMMseed12345");
        assert_eq!(p1.first_video_id.as_deref(), Some("seed1234567"));
        assert_eq!(p1.video_count_text.as_deref(), Some("Mix"));

        let mix_seed_content = serde_json::json!({
            "contentId": "abc123def45",
            "contentType": "LOCKUP_CONTENT_TYPE_PLAYLIST",
            "rendererContext": {
                "commandContext": {
                    "onTap": {
                        "innertubeCommand": {
                            "watchEndpoint": {
                                "playlistId": "RDCLAK5uy_test"
                            }
                        }
                    }
                }
            },
            "metadata": {
                "lockupMetadataViewModel": {
                    "title": { "content": "Mix From Video" }
                }
            }
        });
        let Item::Playlist(p2) = parse_lockup(&mix_seed_content).unwrap() else {
            panic!("expected playlist item");
        };
        assert_eq!(p2.id, "RDCLAK5uy_test");
        assert_eq!(p2.first_video_id.as_deref(), Some("abc123def45"));
    }

    #[test]
    fn effective_gl_and_web_context_handle_all_regions() {
        use crate::config::{ClientConfig, REGION_ALL, WORLD_REGIONS, effective_gl};

        assert_eq!(effective_gl(REGION_ALL), None);
        assert_eq!(effective_gl("all"), None);
        assert_eq!(effective_gl(""), None);
        assert_eq!(effective_gl("   "), None);
        assert_eq!(effective_gl("VN"), Some("VN"));
        assert_eq!(effective_gl(" US "), Some("US"));

        assert_eq!(ClientConfig::default().region, REGION_ALL);
        assert_eq!(WORLD_REGIONS.len(), 34);
        assert_eq!(WORLD_REGIONS[0], ("ALL", "All regions (Global)"));

        let global_client = YtClient::new(ClientConfig::default()).unwrap();
        let ctx = global_client.web_context();
        assert_eq!(ctx["client"]["hl"], "en");
        assert!(ctx["client"].get("gl").is_none());

        let jp_ctx = global_client.web_context_override(Some(Some("JP")), Some("ja"));
        assert_eq!(jp_ctx["client"]["gl"], "JP");
        assert_eq!(jp_ctx["client"]["hl"], "ja");

        let unpinned_ctx = global_client.web_context_override(Some(None), None);
        assert!(unpinned_ctx["client"].get("gl").is_none());

        let vn_client = YtClient::new(ClientConfig {
            language: "vi".into(),
            region: "VN".into(),
            ..Default::default()
        })
        .unwrap();
        let vn_ctx = vn_client.web_context();
        assert_eq!(vn_ctx["client"]["gl"], "VN");
        assert_eq!(vn_ctx["client"]["hl"], "vi");

        let all_override = vn_client.web_context_override(Some(Some("ALL")), None);
        assert!(all_override["client"].get("gl").is_none());
    }

    #[test]
    fn multi_region_interleave_and_continuation_roundtrip() {
        let reg_tok = encode_reg_cont("JP", "tok_abc:1");
        assert_eq!(reg_tok, "ytreg:JP:tok_abc:1");
        assert_eq!(
            decode_reg_cont(&reg_tok),
            Some(("JP".into(), "tok_abc:1".into()))
        );
        assert_eq!(decode_reg_cont("plain_tok"), None);
        assert_eq!(decode_reg_cont("ytreg::tok"), None);
        assert_eq!(decode_reg_cont("ytreg:JP:"), None);
        assert_eq!(encode_multi_cont(&[]), None);

        let vid = |id: &str| {
            Item::Video(VideoItem {
                id: id.into(),
                title: id.into(),
                ..Default::default()
            })
        };
        let chan = |id: &str| {
            Item::Channel(ChannelItem {
                id: id.into(),
                name: id.into(),
                ..Default::default()
            })
        };
        let pl = |id: &str| {
            Item::Playlist(PlaylistItem {
                id: id.into(),
                title: id.into(),
                ..Default::default()
            })
        };
        let post = |id: &str| {
            Item::Post(PostItem {
                id: id.into(),
                content: id.into(),
                ..Default::default()
            })
        };

        let p0 = Page {
            items: vec![vid("v1"), chan("c1"), vid("v2")],
            continuation: Some("cont_primary".into()),
            spelling_correction: None,
        };
        let p1 = Page {
            items: vec![vid("v1"), pl("p1"), post("post1")],
            continuation: Some("cont_us".into()),
            spelling_correction: Some("did you mean rust".into()),
        };
        let p2 = Page {
            items: vec![vid("v3"), pl("p1")],
            continuation: None,
            spelling_correction: Some("ignored second".into()),
        };

        let merged = interleave_shard_pages(
            vec![Some(p0), None, Some(p1), Some(p2)],
            vec![
                (None, None),
                (Some("DEAD".into()), Some("en".into())),
                (Some("US".into()), Some("en".into())),
                (Some("VN".into()), Some("vi".into())),
            ],
        );

        let keys: Vec<String> = merged.items.iter().map(item_canonical_key).collect();
        assert_eq!(
            keys,
            vec!["v:v1", "p:p1", "v:v3", "c:c1", "post:post1", "v:v2"]
        );
        assert_eq!(
            merged.spelling_correction.as_deref(),
            Some("did you mean rust")
        );

        let cont = merged.continuation.expect("expected packed continuation");
        assert!(cont.starts_with(MULTI_CONT_PREFIX));
        let decoded = decode_multi_cont(&cont).expect("valid multi cont");
        assert_eq!(
            decoded,
            vec![
                SearchShardCont {
                    gl: None,
                    hl: None,
                    token: "cont_primary".into(),
                },
                SearchShardCont {
                    gl: Some("US".into()),
                    hl: Some("en".into()),
                    token: "cont_us".into(),
                },
            ]
        );

        let no_cont = interleave_shard_pages(
            vec![Some(Page {
                items: vec![vid("v9")],
                continuation: None,
                spelling_correction: None,
            })],
            vec![(None, None)],
        );
        assert_eq!(no_cont.continuation, None);
    }

    #[test]
    fn rejects_youtube_premium_promo_lockup_and_tile() {
        let promo_lockup = json!({
            "contentId": "sb-acq-c-projectemu-wn-NNDc",
            "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "metadata": {
                "lockupMetadataViewModel": {
                    "title": { "content": "Upgrade to YouTube Premium for free" },
                    "metadata": {
                        "contentMetadataViewModel": {
                            "metadataRows": [{
                                "metadataParts": [{
                                    "text": { "content": "YouTube and YouTube Music ad-free, offline, and in the background" }
                                }]
                            }]
                        }
                    }
                }
            }
        });
        assert!(parse_lockup(&promo_lockup).is_none());

        let promo_tile = json!({
            "contentId": "sb-acq-c-projectemu-wn-NNDc",
            "contentType": "TILE_CONTENT_TYPE_VIDEO",
            "metadata": {
                "tileMetadataRenderer": {
                    "title": { "simpleText": "Upgrade to YouTube Premium for free" },
                    "lines": [{
                        "lineRenderer": {
                            "items": [{
                                "lineItemRenderer": {
                                    "text": { "simpleText": "YouTube and YouTube Music ad-free, offline, and in the background" }
                                }
                            }]
                        }
                    }]
                }
            }
        });
        assert!(parse_tile(&promo_tile).is_none());

        let empty_type_tile = json!({
            "contentId": "dQw4w9WgXcQ",
            "metadata": {
                "tileMetadataRenderer": {
                    "title": { "simpleText": "Missing watch endpoint" }
                }
            }
        });
        assert!(parse_tile(&empty_type_tile).is_none());
    }

    #[test]
    fn rejects_lockup_with_valid_id_but_promo_ontap() {
        let base_meta = json!({
            "lockupMetadataViewModel": {
                "title": { "content": "Promo disguised as video" }
            }
        });

        let url_tap = json!({
            "contentId": "dQw4w9WgXcQ",
            "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "rendererContext": {
                "commandContext": {
                    "onTap": {
                        "innertubeCommand": {
                            "urlEndpoint": { "url": "https://www.youtube.com/premium" }
                        }
                    }
                }
            },
            "metadata": base_meta
        });
        assert!(parse_lockup(&url_tap).is_none());

        let ypc_tap = json!({
            "contentId": "dQw4w9WgXcQ",
            "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "onTap": {
                "innertubeCommand": {
                    "ypcGetOffersEndpoint": { "params": "offer_params" }
                }
            },
            "metadata": base_meta
        });
        assert!(parse_lockup(&ypc_tap).is_none());

        let browse_promo_tap = json!({
            "contentId": "dQw4w9WgXcQ",
            "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "rendererContext": {
                "commandContext": {
                    "onTap": {
                        "innertubeCommand": {
                            "browseEndpoint": { "browseId": "SPunlimited_promo" }
                        }
                    }
                }
            },
            "metadata": base_meta
        });
        assert!(parse_lockup(&browse_promo_tap).is_none());
    }

    #[test]
    fn is_ad_and_renderers_catch_promos_and_invalid_ids() {
        assert!(is_ad(&json!({ "mealbarPromoRenderer": {} })));
        assert!(is_ad(&json!({ "compactPromotedItemRenderer": {} })));
        assert!(is_ad(&json!({ "feedNudgeRenderer": {} })));
        assert!(is_ad(&json!({ "onTap": { "ypcGetOffersEndpoint": {} } })));
        assert!(is_ad(&json!({ "loggingContext": { "promoId": "promo_123" } })));

        assert!(parse_reel_item(&json!({ "videoId": "bad_id" })).is_none());
        assert!(parse_shorts_lockup(&json!({ "entityId": "shorts-shelf-item-bad" })).is_none());
        assert!(
            extract_resolved_endpoint(&json!({
                "watchEndpoint": { "videoId": "sb-acq-c-projectemu-wn-NNDc" }
            }))
            .is_none()
        );
        assert!(
            parse_channel_renderer(&json!({
                "channelId": "UC123",
                "mealbarPromoRenderer": {}
            }))
            .is_none()
        );
        assert!(
            parse_playlist_renderer(&json!({
                "playlistId": "PL123",
                "promoId": "p1"
            }))
            .is_none()
        );
    }

    #[test]
    fn parse_lockup_playlist_strips_vl_prefix_from_browse_and_content_id() {
        let from_browse = json!({
            "contentId": "VLPLMusicEmpty1",
            "contentType": "LOCKUP_CONTENT_TYPE_PLAYLIST",
            "rendererContext": {
                "commandContext": {
                    "onTap": {
                        "innertubeCommand": {
                            "browseEndpoint": { "browseId": "VLPLMusicBrowse1" }
                        }
                    }
                }
            },
            "metadata": {
                "lockupMetadataViewModel": {
                    "title": { "content": "Empty Cloud Playlist" }
                }
            }
        });
        match parse_lockup(&from_browse) {
            Some(Item::Playlist(pl)) => {
                assert_eq!(pl.id, "PLMusicBrowse1");
                assert_eq!(pl.title, "Empty Cloud Playlist");
            }
            other => panic!("expected playlist, got {other:?}"),
        }

        let from_content = json!({
            "contentId": "VLPLMusicContent2",
            "contentType": "LOCKUP_CONTENT_TYPE_PLAYLIST",
            "metadata": {
                "lockupMetadataViewModel": {
                    "title": { "content": "Content VL Stripped" }
                }
            }
        });
        match parse_lockup(&from_content) {
            Some(Item::Playlist(pl)) => assert_eq!(pl.id, "PLMusicContent2"),
            other => panic!("expected playlist, got {other:?}"),
        }
    }

    #[test]
    fn walk_items_rejects_parent_promo_wrapper_and_invalid_first_video_id() {
        let wrapped = json!({
            "promoId": "promo_wrapper",
            "contents": [
                {
                    "videoRenderer": {
                        "videoId": "dQw4w9WgXcQ",
                        "title": { "simpleText": "Nested Promo Video" }
                    }
                }
            ]
        });
        let mut page = Page::default();
        walk_items(&wrapped, &mut page);
        assert!(page.items.is_empty());

        let invalid_lockup_pl = json!({
            "contentId": "RDbad!id123",
            "contentType": "LOCKUP_CONTENT_TYPE_PLAYLIST",
            "rendererContext": {
                "commandContext": {
                    "onTap": {
                        "innertubeCommand": {
                            "watchEndpoint": {
                                "playlistId": "RDdQw4w9WgXcQ",
                                "videoId": "not_valid_id!"
                            }
                        }
                    }
                }
            },
            "metadata": {
                "lockupMetadataViewModel": {
                    "title": { "content": "Mix" }
                }
            }
        });
        match parse_lockup(&invalid_lockup_pl) {
            Some(Item::Playlist(pl)) => assert_eq!(pl.first_video_id, None),
            other => panic!("expected playlist, got {other:?}"),
        }

        let invalid_pl_renderer = json!({
            "playlistId": "PL123",
            "title": { "simpleText": "Playlist" },
            "navigationEndpoint": {
                "watchEndpoint": { "videoId": "bad" }
            }
        });
        assert_eq!(
            parse_playlist_renderer(&invalid_pl_renderer)
                .unwrap()
                .first_video_id,
            None
        );
    }

    #[test]
    fn parse_lockup_rejects_promo_and_invalid_playlist_or_channel_ids() {
        let meta = json!({
            "lockupMetadataViewModel": {
                "title": { "content": "Promo Card" }
            }
        });
        for bad_pl_id in [
            "SPunlimited",
            "FEpremium",
            "SPyoutube_premium",
            "FEcommerce",
            "sb-acq-c-projectemu-wn-NNDc",
            "bad!id",
            "",
        ] {
            let lockup = json!({
                "contentId": bad_pl_id,
                "contentType": "LOCKUP_CONTENT_TYPE_PLAYLIST",
                "metadata": meta
            });
            assert!(
                parse_lockup(&lockup).is_none(),
                "playlist lockup should reject {bad_pl_id}"
            );
        }
        for bad_ch_id in [
            "SPunlimited",
            "FEpremium",
            "FEcommerce",
            "sb-acq-c-projectemu-wn-NNDc",
            "UC",
            "invalid channel!",
            "",
        ] {
            let lockup = json!({
                "contentId": bad_ch_id,
                "contentType": "LOCKUP_CONTENT_TYPE_CHANNEL",
                "metadata": meta
            });
            assert!(
                parse_lockup(&lockup).is_none(),
                "channel lockup should reject {bad_ch_id}"
            );
        }
        let valid_ch = json!({
            "contentId": "UC_x5XG1OV2P6uZZ5FSM9Ttw",
            "contentType": "LOCKUP_CONTENT_TYPE_CHANNEL",
            "metadata": meta
        });
        assert!(matches!(parse_lockup(&valid_ch), Some(Item::Channel(_))));
    }

    #[tokio::test]
    async fn shorts_feed_rejects_invalid_seed_video_id() {
        let client = YtClient::new(Default::default()).unwrap();
        let err = client
            .shorts_feed(None, Some("sb-acq-c-projectemu-wn-NNDc"))
            .await
            .unwrap_err();
        assert!(matches!(err, YtError::UnexpectedResponse(_)));
    }

    #[test]
    fn idempotent_innertube_endpoint_allowlist_excludes_mutations() {
        for ep in [
            "browse",
            "/browse",
            "next",
            "search",
            "player",
            "get_transcript",
            "guide",
            "notification/get_unseen_count",
            "account/account_menu",
            "navigation/resolve_url",
        ] {
            assert!(is_idempotent_innertube_endpoint(ep), "should retry {ep}");
        }
        for ep in [
            "like/like",
            "like/dislike",
            "subscription/subscribe",
            "comment/create_comment",
            "browse/edit_playlist",
            "playlist/create",
            "feedback",
            "live_chat/send_message",
        ] {
            assert!(!is_idempotent_innertube_endpoint(ep), "must not retry {ep}");
        }
    }
}
