use chrono::DateTime;
use parking_lot::{Mutex, RwLock};
use rand::distr::{Alphanumeric, SampleString};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use url::Url;
use yt_core::VideoItem;
use yt_core::json::{compact_number, relative_from_ts, s};

const MAX_BRANDING_CACHE: usize = 1_000;
const MAX_SPONSOR_CACHE: usize = 128;
const MAX_RYD_CACHE: usize = 128;
const SERVICE_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const BRANDING_NONE_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const DEARROW_CONCURRENCY: usize = 8;

fn cache_get_ttl<V: Clone>(
    cache: &HashMap<String, (Instant, V)>,
    key: &str,
    ttl: Duration,
) -> Option<V> {
    let (ts, val) = cache.get(key)?;
    (ts.elapsed() < ttl).then(|| val.clone())
}

fn cache_put_ttl<V>(
    cache: &mut HashMap<String, (Instant, V)>,
    key: String,
    val: V,
    max_entries: usize,
    ttl: Duration,
) {
    cache.retain(|_, (ts, _)| ts.elapsed() < ttl);
    if cache.len() >= max_entries && !cache.contains_key(&key) {
        let mut oldest: Vec<(String, Instant)> = cache
            .iter()
            .map(|(k, (ts, _))| (k.clone(), *ts))
            .collect();
        oldest.sort_unstable_by_key(|(_, ts)| *ts);
        let remove_count = (oldest.len() / 2).max(1);
        for (k, _) in oldest.into_iter().take(remove_count) {
            cache.remove(&k);
        }
    }
    cache.insert(key, (Instant::now(), val));
}

fn branding_entry_fresh(val: &Option<DeArrowBranding>, inserted_at: Instant) -> bool {
    let ttl = if val.is_some() {
        SERVICE_CACHE_TTL
    } else {
        BRANDING_NONE_CACHE_TTL
    };
    inserted_at.elapsed() < ttl
}

fn branding_cache_insert(
    cache: &mut HashMap<String, (Option<DeArrowBranding>, Instant)>,
    key: String,
    val: Option<DeArrowBranding>,
) {
    cache.retain(|_, (v, ts)| branding_entry_fresh(v, *ts));
    if cache.len() >= MAX_BRANDING_CACHE && !cache.contains_key(&key) {
        let mut oldest: Vec<(String, Instant)> = cache
            .iter()
            .map(|(k, (_, ts))| (k.clone(), *ts))
            .collect();
        oldest.sort_unstable_by_key(|(_, ts)| *ts);
        let remove_count = (oldest.len() / 2).max(1);
        for (k, _) in oldest.into_iter().take(remove_count) {
            cache.remove(&k);
        }
    }
    cache.insert(key, (val, Instant::now()));
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("network request failed: {0}")]
    Http(#[from] reqwest::Error),

    #[error("HTTP {status} from {url}: {body}")]
    HttpStatus {
        status: u16,
        url: String,
        body: String,
    },

    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("invalid URL: {0}")]
    Url(#[from] url::ParseError),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("update error: {0}")]
    Update(String),
}

pub type Result<T> = std::result::Result<T, ServiceError>;

pub mod updater;
pub use updater::{
    CURRENT_VERSION, GITHUB_REPO, InstalledAction, LATEST_RELEASE_API_URL, RELEASES_PAGE_URL,
    ReleaseInfo, UpdateCheckOutcome, UpdateProgress, UpdateStage, UpdateTarget,
    apply_downloaded_update, cleanup_old_update_files, extract_tar_gz_entry, extract_zip_entry,
    is_newer_version, parse_semver, parse_sha256sums,
};

pub const SB_CATEGORIES: &[(&str, &str, u32)] = &[
    ("sponsor", "Sponsor", 0x00d400),
    ("selfpromo", "Unpaid/Self Promotion", 0xffff00),
    ("interaction", "Interaction Reminder", 0xcc00ff),
    ("intro", "Intermission/Intro", 0x00ffff),
    ("outro", "Endcards/Credits", 0x0202ed),
    ("preview", "Preview/Recap", 0x008fd6),
    ("hook", "Hook/Greetings", 0x395699),
    ("music_offtopic", "Music: Non-Music", 0xff9900),
    ("filler", "Filler Tangent", 0x7300ff),
    ("poi_highlight", "Highlight", 0xff1684),
    ("exclusive_access", "Exclusive Access", 0x008a5c),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SponsorSegment {
    pub category: String,
    pub action: String,
    pub start: f64,
    pub end: f64,
    pub uuid: String,
}

pub fn sponsor_category_color(cat: &str) -> u32 {
    SB_CATEGORIES
        .iter()
        .find(|c| c.0 == cat)
        .map(|c| c.2)
        .unwrap_or(0xaaaaaa)
}

pub fn sponsor_category_name(cat: &str) -> &'static str {
    SB_CATEGORIES
        .iter()
        .find(|c| c.0 == cat)
        .map(|c| c.1)
        .unwrap_or("Segment")
}

pub fn new_sb_user_id() -> String {
    Alphanumeric.sample_string(&mut rand::rng(), 36)
}

pub fn format_saved_minutes(m: f64) -> String {
    let total = m.max(0.0).round() as u64;
    let (d, h, min) = (total / 1440, (total % 1440) / 60, total % 60);
    let plural = |n: u64, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    if d > 0 {
        format!("{} {}", plural(d, "day"), plural(h, "hour"))
    } else if h > 0 {
        format!("{} {}", plural(h, "hour"), plural(min, "minute"))
    } else {
        plural(min, "minute")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeArrowBranding {
    pub title: Option<String>,
    pub thumbnail_time: Option<f64>,
}

pub fn dearrow_thumbnail_url(video_id: &str, time: f64) -> String {
    format!("https://dearrow-thumb.ajay.app/api/v1/getThumbnail?videoID={video_id}&time={time}")
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RydVotes {
    pub likes: u64,
    pub dislikes: u64,
    pub views: u64,
    pub rating: f64,
}

type BrandingCache = HashMap<String, (Option<DeArrowBranding>, Instant)>;
type SponsorCache = HashMap<String, (Instant, Vec<SponsorSegment>)>;

#[derive(Clone)]
pub struct ServicesClient {
    http: Arc<RwLock<reqwest::Client>>,
    branding_cache: Arc<Mutex<BrandingCache>>,
    dearrow_sem: Arc<Semaphore>,
    sponsor_cache: Arc<Mutex<SponsorCache>>,
    ryd_cache: Arc<Mutex<HashMap<String, (Instant, RydVotes)>>>,
}

impl ServicesClient {
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            http: Arc::new(RwLock::new(http)),
            branding_cache: Arc::new(Mutex::new(HashMap::new())),
            dearrow_sem: Arc::new(Semaphore::new(DEARROW_CONCURRENCY)),
            sponsor_cache: Arc::new(Mutex::new(HashMap::new())),
            ryd_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn update_http_client(&self, http: reqwest::Client) {
        *self.http.write() = http;
    }

    fn http(&self) -> reqwest::Client {
        self.http.read().clone()
    }

    pub async fn sponsor_segments(
        &self,
        video_id: &str,
        server: &str,
        categories: &[String],
    ) -> Result<Vec<SponsorSegment>> {
        if video_id.is_empty() || categories.is_empty() {
            return Ok(Vec::new());
        }
        let (cache_key, cats_json) = sponsor_cache_key_and_json(server, categories, video_id)?;
        let trimmed_server = server.trim_end_matches('/');
        if let Some(cached) = cache_get_ttl(&self.sponsor_cache.lock(), &cache_key, SERVICE_CACHE_TTL) {
            return Ok(cached);
        }
        let base = format!(
            "{trimmed_server}/api/skipSegments/{}",
            sha_prefix(video_id)
        );
        let mut url = Url::parse(&base)?;
        url.query_pairs_mut()
            .append_pair("categories", &cats_json)
            .append_pair("actionTypes", r#"["skip","mute","poi","full"]"#);

        let url_str = url.to_string();
        let resp = self
            .http()
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            cache_put_ttl(
                &mut self.sponsor_cache.lock(),
                cache_key,
                Vec::new(),
                MAX_SPONSOR_CACHE,
                SERVICE_CACHE_TTL,
            );
            return Ok(Vec::new());
        }
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(ServiceError::HttpStatus {
                status: status.as_u16(),
                url: url_str,
                body: body.chars().take(300).collect(),
            });
        }

        let v: Value = serde_json::from_str(&body)?;
        let mut out = Vec::new();
        for entry in v.as_array().into_iter().flatten() {
            if entry.get("videoID").and_then(Value::as_str) != Some(video_id) {
                continue;
            }
            for seg in entry
                .get("segments")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let arr = seg.get("segment").and_then(Value::as_array);
                let (Some(start), Some(end)) = (
                    arr.and_then(|a| a.first()).and_then(Value::as_f64),
                    arr.and_then(|a| a.get(1)).and_then(Value::as_f64),
                ) else {
                    continue;
                };
                out.push(SponsorSegment {
                    category: s(seg, "/category").unwrap_or_default(),
                    action: s(seg, "/actionType").unwrap_or_else(|| "skip".into()),
                    start,
                    end,
                    uuid: s(seg, "/UUID").unwrap_or_default(),
                });
            }
        }
        out.sort_by(|a, b| a.start.total_cmp(&b.start));
        cache_put_ttl(
            &mut self.sponsor_cache.lock(),
            cache_key,
            out.clone(),
            MAX_SPONSOR_CACHE,
            SERVICE_CACHE_TTL,
        );
        Ok(out)
    }

    pub async fn sponsor_viewed(&self, server: &str, uuid: &str) {
        if uuid.is_empty() {
            return;
        }
        let base = format!("{}/api/viewedVideoSponsorTime", server.trim_end_matches('/'));
        let Ok(mut url) = Url::parse(&base) else {
            return;
        };
        url.query_pairs_mut().append_pair("UUID", uuid);
        let _ = self.http().post(url).json(&Value::Null).send().await;
    }

    pub async fn sponsor_vote(
        &self,
        server: &str,
        uuid: &str,
        user_id: &str,
        up: bool,
    ) -> Result<()> {
        let base = format!("{}/api/voteOnSponsorTime", server.trim_end_matches('/'));
        let mut url = Url::parse(&base)?;
        url.query_pairs_mut()
            .append_pair("UUID", uuid)
            .append_pair("userID", user_id)
            .append_pair("type", if up { "1" } else { "0" });

        let url_str = url.to_string();
        let resp = self.http().post(url).json(&json!({})).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(ServiceError::HttpStatus {
                status: status.as_u16(),
                url: url_str,
                body: body.chars().take(300).collect(),
            });
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn sponsor_submit(
        &self,
        server: &str,
        video_id: &str,
        start: f64,
        end: f64,
        category: &str,
        action_type: &str,
        user_id: &str,
    ) -> Result<()> {
        let (url, payload) =
            build_sponsor_submit_request(server, video_id, start, end, category, action_type, user_id)?;
        let url_str = url.to_string();
        let resp = self.http().post(url).json(&payload).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(ServiceError::HttpStatus {
                status: status.as_u16(),
                url: url_str,
                body: body.chars().take(300).collect(),
            });
        }
        Ok(())
    }

    pub fn branding_cached(&self, video_id: &str) -> Option<Option<DeArrowBranding>> {
        let mut cache = self.branding_cache.lock();
        let (val, inserted_at) = cache.get(video_id)?;
        if branding_entry_fresh(val, *inserted_at) {
            Some(val.clone())
        } else {
            cache.remove(video_id);
            None
        }
    }

    pub async fn dearrow_branding(&self, video_id: &str) -> Option<DeArrowBranding> {
        if video_id.is_empty() {
            return None;
        }
        if let Some(cached) = self.branding_cached(video_id) {
            return cached;
        }

        let _permit = self.dearrow_sem.acquire().await.ok()?;
        if let Some(cached) = self.branding_cached(video_id) {
            return cached;
        }

        let url = format!("https://sponsor.ajay.app/api/branding/{}", sha_prefix(video_id));
        let resp = self
            .http()
            .get(&url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .ok()?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            branding_cache_insert(&mut self.branding_cache.lock(), video_id.to_string(), None);
            return None;
        }
        if !status.is_success() {
            return None;
        }
        let v: Value = resp.json().await.ok()?;
        let res = parse_dearrow_entry(&v, video_id);
        let mut cache = self.branding_cache.lock();
        if let Some(obj) = v.as_object() {
            for (sib_id, entry_val) in obj {
                let parsed = parse_dearrow_value(entry_val);
                branding_cache_insert(&mut cache, sib_id.clone(), parsed);
            }
        }
        if !cache.contains_key(video_id) {
            branding_cache_insert(&mut cache, video_id.to_string(), res.clone());
        }
        res
    }

    pub async fn ryd_votes(&self, video_id: &str) -> Result<RydVotes> {
        if let Some(cached) = cache_get_ttl(&self.ryd_cache.lock(), video_id, SERVICE_CACHE_TTL) {
            return Ok(cached);
        }
        let mut url = Url::parse("https://returnyoutubedislikeapi.com/votes")?;
        url.query_pairs_mut().append_pair("videoId", video_id);
        let url_str = url.to_string();
        let resp = self
            .http()
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(ServiceError::HttpStatus {
                status: status.as_u16(),
                url: url_str,
                body: body.chars().take(300).collect(),
            });
        }

        let v: Value = serde_json::from_str(&body)?;
        let votes = RydVotes {
            likes: v.get("likes").and_then(Value::as_u64).unwrap_or(0),
            dislikes: v.get("dislikes").and_then(Value::as_u64).unwrap_or(0),
            views: v.get("viewCount").and_then(Value::as_u64).unwrap_or(0),
            rating: v.get("rating").and_then(Value::as_f64).unwrap_or(0.0),
        };
        cache_put_ttl(
            &mut self.ryd_cache.lock(),
            video_id.to_string(),
            votes.clone(),
            MAX_RYD_CACHE,
            SERVICE_CACHE_TTL,
        );
        Ok(votes)
    }

    pub async fn channel_rss(&self, channel_id: &str) -> Result<(String, Vec<VideoItem>)> {
        let mut url = Url::parse("https://www.youtube.com/feeds/videos.xml")?;
        url.query_pairs_mut().append_pair("channel_id", channel_id);
        let url_str = url.to_string();
        let resp = self.http().get(url).send().await?;
        let status = resp.status();
        let xml = resp.text().await?;
        if !status.is_success() {
            return Err(ServiceError::HttpStatus {
                status: status.as_u16(),
                url: url_str,
                body: xml.chars().take(300).collect(),
            });
        }
        Ok(parse_rss_xml(channel_id, &xml))
    }
}

fn build_sponsor_submit_request(
    server: &str,
    video_id: &str,
    start: f64,
    end: f64,
    category: &str,
    action_type: &str,
    user_id: &str,
) -> Result<(Url, Value)> {
    let server = server.trim();
    let video_id = video_id.trim();
    let category = category.trim();
    let action_type = action_type.trim();
    let user_id = user_id.trim();

    if server.is_empty() {
        return Err(ServiceError::InvalidInput("server URL cannot be empty".into()));
    }
    if video_id.is_empty() {
        return Err(ServiceError::InvalidInput("video_id cannot be empty".into()));
    }
    if user_id.is_empty() {
        return Err(ServiceError::InvalidInput("user_id cannot be empty".into()));
    }
    if category.is_empty() {
        return Err(ServiceError::InvalidInput("category cannot be empty".into()));
    }
    if action_type.is_empty() {
        return Err(ServiceError::InvalidInput("action_type cannot be empty".into()));
    }
    if !start.is_finite() || start < 0.0 {
        return Err(ServiceError::InvalidInput(
            "start must be a finite number >= 0.0".into(),
        ));
    }
    let is_poi = action_type == "poi" || category == "poi";
    let is_full = action_type == "full" || category == "full";
    if !end.is_finite() {
        return Err(ServiceError::InvalidInput(
            "end must be a finite number".into(),
        ));
    }
    let valid_range = if is_full {
        (start == 0.0 && end == 0.0) || end > start
    } else if is_poi {
        end >= start
    } else {
        end > start
    };
    if !valid_range {
        return Err(ServiceError::InvalidInput(
            "end must be a finite number > start".into(),
        ));
    }

    let base = format!("{}/api/skipSegments", server.trim_end_matches('/'));
    let url = Url::parse(&base)?;
    let payload = json!({
        "videoID": video_id,
        "startTime": start,
        "endTime": end,
        "category": category,
        "userID": user_id,
        "actionType": action_type,
        "userAgent": format!("YouTubeRust/{}", env!("CARGO_PKG_VERSION")),
    });
    Ok((url, payload))
}

fn sponsor_cache_key_and_json(
    server: &str,
    categories: &[String],
    video_id: &str,
) -> Result<(String, String)> {
    let mut sorted: Vec<&str> = categories.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.dedup();
    let cats_json = serde_json::to_string(&sorted)?;
    let trimmed_server = server.trim_end_matches('/');
    Ok((format!("{trimmed_server}|{cats_json}|{video_id}"), cats_json))
}

fn sha_prefix(id: &str) -> String {
    let h = Sha256::digest(id.as_bytes());
    format!("{:02x}{:02x}", h[0], h[1])
}

fn pick_top_dearrow_entry(arr: &[Value]) -> Option<&Value> {
    let top = arr.iter().find(|x| {
        x.get("locked").and_then(Value::as_bool).unwrap_or(false)
            || x.get("votes").and_then(Value::as_i64).unwrap_or(0) >= 0
    })?;
    if top.get("original").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    Some(top)
}

fn parse_dearrow_value(e: &Value) -> Option<DeArrowBranding> {
    let title = e
        .get("titles")
        .and_then(Value::as_array)
        .and_then(|t| pick_top_dearrow_entry(t))
        .and_then(|x| x.get("title").and_then(Value::as_str))
        .map(|t| t.replace('>', "").trim().to_string())
        .filter(|t| !t.is_empty());
    let thumbnail_time = e
        .get("thumbnails")
        .and_then(Value::as_array)
        .and_then(|t| pick_top_dearrow_entry(t))
        .and_then(|x| x.get("timestamp").and_then(Value::as_f64))
        .filter(|ts| ts.is_finite() && *ts >= 0.0);
    if title.is_none() && thumbnail_time.is_none() {
        return None;
    }
    Some(DeArrowBranding {
        title,
        thumbnail_time,
    })
}

fn parse_dearrow_entry(v: &Value, video_id: &str) -> Option<DeArrowBranding> {
    v.get(video_id).and_then(parse_dearrow_value)
}

fn parse_rss_xml(channel_id: &str, xml: &str) -> (String, Vec<VideoItem>) {
    let mut entries = xml.split("<entry>");
    let header = entries.next().unwrap_or("");
    let channel_name = xml_tag(header, "title").unwrap_or_default();
    let mut out = Vec::new();
    for entry in entries {
        let Some(id) = xml_tag(entry, "yt:videoId") else {
            continue;
        };
        let id = id.trim().to_string();
        if id.is_empty() {
            continue;
        }
        let published = xml_tag(entry, "published").and_then(|p| parse_iso8601(&p));
        let views =
            xml_attr(entry, "media:statistics", "views").and_then(|v| v.parse::<u64>().ok());
        let link = xml_attr(entry, "link", "href").unwrap_or_default();
        out.push(VideoItem {
            title: xml_tag(entry, "title").unwrap_or_default(),
            channel_name: channel_name.clone(),
            channel_id: Some(channel_id.to_string()),
            thumbnail: format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg"),
            views_text: views.map(|v| format!("{} views", compact_number(v))),
            published_text: published.map(relative_from_ts),
            published_ts: published,
            is_short: link.contains("/shorts/"),
            id,
            ..Default::default()
        });
    }
    (channel_name, out)
}

fn xml_tag(s: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut rest = s;
    while let Some(pos) = rest.find(&open) {
        let after = &rest[pos + open.len()..];
        if after.starts_with('>') || after.starts_with(char::is_whitespace) {
            let end = after.find('>')?;
            if after[..end].ends_with('/') {
                rest = &after[end + 1..];
                continue;
            }
            let body = &after[end + 1..];
            let close_pos = body.find(&close)?;
            return Some(unescape_xml(&body[..close_pos]));
        }
        rest = after;
    }
    None
}

fn xml_attr(s: &str, tag: &str, attr: &str) -> Option<String> {
    let open = format!("<{tag}");
    let mut rest = s;
    while let Some(pos) = rest.find(&open) {
        let after = &rest[pos + open.len()..];
        if after.starts_with(char::is_whitespace) {
            let end = after.find('>')?;
            let attrs = &after[..end];
            if let Some(val) = find_attr_value(attrs, attr) {
                return Some(unescape_xml(val));
            }
            rest = &after[end + 1..];
            continue;
        }
        rest = after;
    }
    None
}

fn find_attr_value<'a>(attrs: &'a str, attr: &str) -> Option<&'a str> {
    for quote in ['"', '\''] {
        let needle = format!("{attr}={quote}");
        let mut search_from = 0;
        while let Some(rel) = attrs[search_from..].find(&needle) {
            let idx = search_from + rel;
            let boundary_ok = idx == 0 || attrs.as_bytes()[idx - 1].is_ascii_whitespace();
            if boundary_ok {
                let val = &attrs[idx + needle.len()..];
                if let Some(q) = val.find(quote) {
                    return Some(&val[..q]);
                }
            }
            search_from = idx + needle.len();
        }
    }
    None
}

fn unescape_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn parse_iso8601(s: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(s.trim())
        .ok()
        .map(|d| d.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha_prefix_matches_known_vectors() {
        assert_eq!(sha_prefix("dQw4w9WgXcQ"), "5f6b");
        assert_eq!(sha_prefix("abc"), "ba78");
    }

    #[test]
    fn new_sb_user_id_is_36_alphanumerics() {
        let id1 = new_sb_user_id();
        let id2 = new_sb_user_id();
        assert_eq!(id1.len(), 36);
        assert_eq!(id2.len(), 36);
        assert!(id1.chars().all(|c| c.is_ascii_alphanumeric()));
        assert!(id2.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(id1, id2);
    }

    #[test]
    fn sponsor_category_lookup() {
        assert_eq!(SB_CATEGORIES.len(), 11);
        assert_eq!(sponsor_category_color("sponsor"), 0x00d400);
        assert_eq!(sponsor_category_name("sponsor"), "Sponsor");
        assert_eq!(sponsor_category_color("exclusive_access"), 0x008a5c);
        assert_eq!(sponsor_category_name("exclusive_access"), "Exclusive Access");
        assert_eq!(sponsor_category_color("unknown_category"), 0xaaaaaa);
        assert_eq!(sponsor_category_name("unknown_category"), "Segment");
    }

    #[test]
    fn parse_rss_xml_parses_channel_and_entries() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns:yt="http://www.youtube.com/xml/schemas/2015" xmlns:media="http://search.yahoo.com/mrss/" xmlns="http://www.w3.org/2005/Atom">
 <link rel="self" href="https://www.youtube.com/feeds/videos.xml?channel_id=UCsBjURrPoezykLs9EqgamOA"/>
 <id>yt:channel:UCsBjURrPoezykLs9EqgamOA</id>
 <yt:channelId>UCsBjURrPoezykLs9EqgamOA</yt:channelId>
 <title>Fireship &amp; Friends</title>
 <link rel="alternate" href="https://www.youtube.com/channel/UCsBjURrPoezykLs9EqgamOA"/>
 <published>2017-04-07T18:17:26+00:00</published>
 <entry>
  <id>yt:video:vid12345678</id>
  <yt:videoId>vid12345678</yt:videoId>
  <yt:channelId>UCsBjURrPoezykLs9EqgamOA</yt:channelId>
  <title>Rust &quot;Edition 2024&quot; &amp; Async &#39;Deep Dive&#39;</title>
  <link rel="alternate" href="https://www.youtube.com/watch?v=vid12345678"/>
  <published>2024-05-01T12:00:00+00:00</published>
  <media:group>
   <media:thumbnail url="https://i2.ytimg.com/vi/vid12345678/hqdefault.jpg" width="480" height="360"/>
   <media:community>
    <media:statistics views="12500"/>
   </media:community>
  </media:group>
 </entry>
 <entry>
  <id>yt:video:short999999</id>
  <yt:videoId>short999999</yt:videoId>
  <title>Quick Tip</title>
  <link rel="alternate" href="https://www.youtube.com/shorts/short999999"/>
  <published>2024-05-02T00:00:00+00:00</published>
  <media:group>
   <media:community>
    <media:statistics views="420"/>
   </media:community>
  </media:group>
 </entry>
</feed>"#;

        let (channel_name, videos) = parse_rss_xml("UCsBjURrPoezykLs9EqgamOA", xml);
        assert_eq!(channel_name, "Fireship & Friends");
        assert_eq!(videos.len(), 2);

        let expected_ts = DateTime::parse_from_rfc3339("2024-05-01T12:00:00+00:00")
            .unwrap()
            .timestamp();
        assert_eq!(videos[0].id, "vid12345678");
        assert_eq!(videos[0].title, "Rust \"Edition 2024\" & Async 'Deep Dive'");
        assert_eq!(videos[0].channel_name, "Fireship & Friends");
        assert_eq!(
            videos[0].channel_id.as_deref(),
            Some("UCsBjURrPoezykLs9EqgamOA")
        );
        assert_eq!(
            videos[0].thumbnail,
            "https://i.ytimg.com/vi/vid12345678/mqdefault.jpg"
        );
        assert_eq!(videos[0].views_text.as_deref(), Some("12.5K views"));
        assert_eq!(videos[0].published_ts, Some(expected_ts));
        assert!(videos[0].published_text.is_some());
        assert!(!videos[0].is_short);

        assert_eq!(videos[1].id, "short999999");
        assert_eq!(videos[1].title, "Quick Tip");
        assert_eq!(videos[1].views_text.as_deref(), Some("420 views"));
        assert!(videos[1].is_short);
    }

    #[test]
    fn sponsor_submit_validates_inputs_and_builds_payload() {
        assert!(build_sponsor_submit_request(
            "https://sponsor.ajay.app",
            "",
            10.0,
            20.0,
            "sponsor",
            "skip",
            "user123",
        )
        .is_err());
        assert!(build_sponsor_submit_request(
            "https://sponsor.ajay.app",
            "dQw4w9WgXcQ",
            10.0,
            20.0,
            "sponsor",
            "skip",
            "",
        )
        .is_err());
        assert!(build_sponsor_submit_request(
            "https://sponsor.ajay.app",
            "dQw4w9WgXcQ",
            -1.0,
            20.0,
            "sponsor",
            "skip",
            "user123",
        )
        .is_err());
        assert!(build_sponsor_submit_request(
            "https://sponsor.ajay.app",
            "dQw4w9WgXcQ",
            20.0,
            20.0,
            "sponsor",
            "skip",
            "user123",
        )
        .is_err());
        assert!(build_sponsor_submit_request(
            "https://sponsor.ajay.app",
            "dQw4w9WgXcQ",
            25.0,
            20.0,
            "sponsor",
            "skip",
            "user123",
        )
        .is_err());

        let (url, payload) = build_sponsor_submit_request(
            "https://sponsor.ajay.app/",
            "dQw4w9WgXcQ",
            12.5,
            45.0,
            "sponsor",
            "skip",
            "user123",
        )
        .unwrap();
        assert_eq!(url.as_str(), "https://sponsor.ajay.app/api/skipSegments");
        assert_eq!(payload["videoID"], "dQw4w9WgXcQ");
        assert_eq!(payload["startTime"], 12.5);
        assert_eq!(payload["endTime"], 45.0);
        assert_eq!(payload["category"], "sponsor");
        assert_eq!(payload["actionType"], "skip");
        assert_eq!(payload["userID"], "user123");
        assert!(payload["userAgent"].as_str().unwrap().starts_with("YouTubeRust/"));
    }

    #[tokio::test]
    #[ignore]
    async fn live_services() {
        let http = yt_core::build_http_client(&yt_core::ClientConfig::default()).unwrap();
        let client = ServicesClient::new(http);

        let segs = client
            .sponsor_segments(
                "kJQP7kiw5Fk",
                "https://sponsor.ajay.app",
                &[
                    "sponsor".into(),
                    "selfpromo".into(),
                    "intro".into(),
                    "outro".into(),
                    "music_offtopic".into(),
                ],
            )
            .await
            .unwrap();
        assert!(!segs.is_empty());

        let branding = client.dearrow_branding("dQw4w9WgXcQ").await;
        assert_eq!(client.branding_cached("dQw4w9WgXcQ"), Some(branding));

        let votes = client.ryd_votes("dQw4w9WgXcQ").await.unwrap();
        assert!(votes.likes > 0);

        let (name, vids) = client
            .channel_rss("UCsBjURrPoezykLs9EqgamOA")
            .await
            .unwrap();
        assert!(!name.is_empty());
        assert!(!vids.is_empty());
    }

    #[test]
    fn sponsor_submit_allows_poi_and_full_segments() {
        let (_, poi_payload) = build_sponsor_submit_request(
            "https://sponsor.ajay.app",
            "dQw4w9WgXcQ",
            42.5,
            42.5,
            "poi",
            "poi",
            "user123",
        )
        .unwrap();
        assert_eq!(poi_payload["startTime"], 42.5);
        assert_eq!(poi_payload["endTime"], 42.5);

        let (_, full_payload) = build_sponsor_submit_request(
            "https://sponsor.ajay.app",
            "dQw4w9WgXcQ",
            0.0,
            0.0,
            "full",
            "full",
            "user123",
        )
        .unwrap();
        assert_eq!(full_payload["startTime"], 0.0);
        assert_eq!(full_payload["endTime"], 0.0);

        assert!(build_sponsor_submit_request(
            "https://sponsor.ajay.app",
            "dQw4w9WgXcQ",
            5.0,
            5.0,
            "full",
            "full",
            "user123",
        )
        .is_err());
    }

    #[test]
    fn dearrow_respects_original_top_rank_and_thumbnail_votes() {
        let v_orig = json!({
            "vid1": {
                "titles": [
                    { "original": true, "votes": 10, "locked": false },
                    { "title": "Lower Ranked Title", "original": false, "votes": 5, "locked": false }
                ],
                "thumbnails": [
                    { "original": true, "votes": 5, "locked": false },
                    { "timestamp": 12.5, "original": false, "votes": 2, "locked": false }
                ]
            }
        });
        assert_eq!(parse_dearrow_entry(&v_orig, "vid1"), None);

        let v_thumb_neg = json!({
            "vid2": {
                "titles": [
                    { "title": "Good Title", "original": false, "votes": 3, "locked": false }
                ],
                "thumbnails": [
                    { "timestamp": 9.0, "original": false, "votes": -3, "locked": false },
                    { "timestamp": 15.0, "original": false, "votes": 1, "locked": true }
                ]
            }
        });
        let parsed = parse_dearrow_entry(&v_thumb_neg, "vid2").unwrap();
        assert_eq!(parsed.title.as_deref(), Some("Good Title"));
        assert_eq!(parsed.thumbnail_time, Some(15.0));
    }

    #[test]
    fn sponsor_cache_key_sorts_and_deduplicates_categories() {
        let a = vec![
            "outro".to_string(),
            "sponsor".to_string(),
            "intro".to_string(),
        ];
        let b = vec![
            "intro".to_string(),
            "outro".to_string(),
            "sponsor".to_string(),
            "sponsor".to_string(),
        ];
        let (key_a, json_a) =
            sponsor_cache_key_and_json("https://sponsor.ajay.app/", &a, "dQw4w9WgXcQ").unwrap();
        let (key_b, json_b) =
            sponsor_cache_key_and_json("https://sponsor.ajay.app", &b, "dQw4w9WgXcQ").unwrap();
        assert_eq!(key_a, key_b);
        assert_eq!(json_a, r#"["intro","outro","sponsor"]"#);
        assert_eq!(json_a, json_b);
    }

    #[test]
    fn branding_cached_enforces_some_and_none_ttls() {
        let client = ServicesClient::new(reqwest::Client::new());
        let now = Instant::now();
        let sample = DeArrowBranding {
            title: Some("Clean Title".into()),
            thumbnail_time: Some(5.0),
        };
        {
            let mut cache = client.branding_cache.lock();
            cache.insert(
                "fresh_some".into(),
                (Some(sample.clone()), now - Duration::from_secs(60)),
            );
            cache.insert(
                "expired_some".into(),
                (
                    Some(sample.clone()),
                    now - SERVICE_CACHE_TTL - Duration::from_secs(1),
                ),
            );
            cache.insert(
                "fresh_none".into(),
                (None, now - Duration::from_secs(60)),
            );
            cache.insert(
                "expired_none".into(),
                (
                    None,
                    now - BRANDING_NONE_CACHE_TTL - Duration::from_secs(1),
                ),
            );
        }

        assert_eq!(client.branding_cached("fresh_some"), Some(Some(sample)));
        assert_eq!(client.branding_cached("expired_some"), None);
        assert_eq!(client.branding_cached("fresh_none"), Some(None));
        assert_eq!(client.branding_cached("expired_none"), None);
        assert!(!client.branding_cache.lock().contains_key("expired_some"));
        assert!(!client.branding_cache.lock().contains_key("expired_none"));
    }
}
