use crate::YtClient;
use crate::auth::{
    build_sapisidhash_header, check_innertube_error, extract_json_str_prop, find_matching_brace,
    format_cookie_header, has_valid_web_cookies, parse_datasync_id,
};
use crate::config::{BROWSER_UA, effective_gl};
use crate::error::{Result, YtError};
use crate::json::{best_thumb, fix_url, format_duration, now_unix, relative_from_ts};
use base64::Engine;
use chrono::{DateTime, SecondsFormat};
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const STUDIO_ORIGIN: &str = "https://studio.youtube.com";
pub const STUDIO_INNERTUBE_BASE: &str = "https://studio.youtube.com/youtubei/v1";
pub const WEB_CREATOR_FALLBACK_VERSION: &str = "1.20241203.01.00";
pub const GOOGLE_OAUTH_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GOOGLE_OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const GOOGLE_OAUTH_REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";
pub const YT_DATA_API_BASE: &str = "https://www.googleapis.com/youtube/v3";
pub const YT_DATA_UPLOAD_BASE: &str = "https://www.googleapis.com/upload/youtube/v3";
pub const YT_STUDIO_OAUTH_SCOPE: &str =
    "https://www.googleapis.com/auth/youtube https://www.googleapis.com/auth/youtube.upload";
pub const MAX_THUMBNAIL_BYTES: usize = 2 * 1024 * 1024;

pub const DEFAULT_VIDEO_CATEGORIES: &[(&str, &str)] = &[
    ("1", "Film & Animation"),
    ("2", "Autos & Vehicles"),
    ("10", "Music"),
    ("15", "Pets & Animals"),
    ("17", "Sports"),
    ("19", "Travel & Events"),
    ("20", "Gaming"),
    ("22", "People & Blogs"),
    ("23", "Comedy"),
    ("24", "Entertainment"),
    ("25", "News & Politics"),
    ("26", "Howto & Style"),
    ("27", "Education"),
    ("28", "Science & Technology"),
    ("29", "Nonprofits & Activism"),
];

const STUDIO_BOOTSTRAP_TTL: Duration = Duration::from_secs(30 * 60);
const OAUTH_LOOPBACK_TIMEOUT: Duration = Duration::from_secs(300);
const OAUTH_POLL_INTERVAL: Duration = Duration::from_millis(250);
const PKCE_VERIFIER_CHARS: &[u8] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
const STATE_CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StudioPrivacy {
    Public,
    Unlisted,
    #[default]
    Private,
}

impl StudioPrivacy {
    pub fn as_data_api_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Unlisted => "unlisted",
            Self::Private => "private",
        }
    }

    pub fn as_studio_str(self) -> &'static str {
        match self {
            Self::Public => "PUBLIC",
            Self::Unlisted => "UNLISTED",
            Self::Private => "PRIVATE",
        }
    }

    pub fn from_any_str(raw: &str) -> Self {
        match raw.trim().to_ascii_uppercase().as_str() {
            "PUBLIC" | "VIDEO_PRIVACY_PUBLIC" | "1" => Self::Public,
            "UNLISTED" | "VIDEO_PRIVACY_UNLISTED" | "2" => Self::Unlisted,
            "PRIVATE" | "VIDEO_PRIVACY_PRIVATE" | "3" | "DRAFT" => Self::Private,
            _ => Self::Private,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StudioBackend {
    DataApiV3,
    #[default]
    StudioWeb,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioOAuthConfig {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioOAuthTokens {
    pub client_id: String,
    pub client_secret: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
    pub channel_id: Option<String>,
    pub channel_title: Option<String>,
    pub uploads_playlist_id: Option<String>,
}

#[derive(Debug)]
pub struct StudioOAuthPending {
    listener: TcpListener,
    redirect_uri: String,
    state: String,
    code_verifier: String,
    config: StudioOAuthConfig,
    pub auth_url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioVideoCategory {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StudioVideoItem {
    pub video_id: String,
    pub title: String,
    pub description: String,
    pub thumbnail: Option<String>,
    pub privacy: StudioPrivacy,
    pub is_draft: bool,
    pub publish_at: Option<String>,
    pub published_text: Option<String>,
    pub duration_secs: Option<u64>,
    pub duration_text: Option<String>,
    pub views: u64,
    pub likes: u64,
    pub comments: u64,
    pub status_label: Option<String>,
    pub tags: Vec<String>,
    pub category_id: Option<String>,
    pub made_for_kids: Option<bool>,
    pub allow_comments: Option<bool>,
    pub backend: StudioBackend,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StudioVideoListPage {
    pub items: Vec<StudioVideoItem>,
    pub next_page_token: Option<String>,
    pub backend: StudioBackend,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioUploadInit {
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub category_id: String,
    pub privacy: StudioPrivacy,
    pub made_for_kids: bool,
    pub publish_at: Option<String>,
    pub file_size: u64,
    pub mime_type: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StudioChunkResult {
    Uploading { uploaded_bytes: u64 },
    Completed { video_id: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioVideoMetadataUpdate {
    pub title: Option<String>,
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    pub category_id: Option<String>,
    pub privacy: Option<StudioPrivacy>,
    pub made_for_kids: Option<bool>,
    pub publish_at: Option<String>,
    pub clear_publish_at: bool,
    pub clear_draft: bool,
    pub allow_comments: Option<bool>,
    pub thumbnail_bytes: Option<Vec<u8>>,
    pub thumbnail_mime: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StudioWebBootstrap {
    pub(crate) channel_id: String,
    pub(crate) api_key: String,
    pub(crate) client_version: String,
    pub(crate) delegated_session_id: Option<String>,
    pub(crate) serialized_delegation_context: Option<String>,
    pub(crate) datasync_id: Option<String>,
    pub(crate) xsrf_token: Option<String>,
}

pub fn guess_media_mime_from_ext(path_or_name: &str) -> String {
    let ext = path_or_name
        .rsplit(['/', '\\'])
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, ext)| ext.to_ascii_lowercase());
    match ext.as_deref() {
        Some("mp4" | "m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("avi") => "video/x-msvideo",
        Some("wmv") => "video/x-ms-wmv",
        Some("flv") => "video/x-flv",
        Some("3gp" | "3gpp") => "video/3gpp",
        Some("mpeg" | "mpg") => "video/mpeg",
        Some("ts" | "m2ts") => "video/mp2t",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        _ => "application/octet-stream",
    }
    .to_string()
}

fn default_video_categories() -> Vec<StudioVideoCategory> {
    DEFAULT_VIDEO_CATEGORIES
        .iter()
        .map(|(id, title)| StudioVideoCategory {
            id: (*id).to_string(),
            title: (*title).to_string(),
        })
        .collect()
}

fn random_token(alphabet: &[u8], len: usize) -> String {
    let mut rng = rand::rng();
    (0..len)
        .map(|_| alphabet[rng.random_range(0..alphabet.len())] as char)
        .collect()
}

fn build_pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

fn non_empty_opt(s: Option<String>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

pub(crate) fn parse_studio_bootstrap_html(html: &str) -> Option<StudioWebBootstrap> {
    let mut channel_id = None;
    let mut api_key = None;
    let mut client_version = None;
    let mut delegated_session_id = None;
    let mut serialized_delegation_context = None;
    let mut datasync_id = None;
    let mut xsrf_token = None;

    let mut search_from = 0;
    while let Some(rel) = html[search_from..].find("ytcfg.set") {
        let after_call = search_from + rel + "ytcfg.set".len();
        let trimmed_open = html[after_call..].trim_start();
        let ws_len = html[after_call..].len() - trimmed_open.len();
        if let Some(after_paren) = trimmed_open.strip_prefix('(') {
            let trimmed_obj = after_paren.trim_start();
            let ws2_len = after_paren.len() - trimmed_obj.len();
            if trimmed_obj.starts_with('{') {
                let obj_start = after_call + ws_len + 1 + ws2_len;
                if let Some(obj_end) = find_matching_brace(html, obj_start)
                    && let Ok(val) = serde_json::from_str::<Value>(&html[obj_start..=obj_end])
                {
                    let pick = |dst: &mut Option<String>, key: &str| {
                        if let Some(s) = val
                            .get(key)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            *dst = Some(s.to_string());
                        }
                    };
                    pick(&mut channel_id, "CHANNEL_ID");
                    pick(&mut api_key, "INNERTUBE_API_KEY");
                    pick(&mut client_version, "INNERTUBE_CLIENT_VERSION");
                    pick(&mut delegated_session_id, "DELEGATED_SESSION_ID");
                    pick(
                        &mut serialized_delegation_context,
                        "SERIALIZED_DELEGATION_CONTEXT",
                    );
                    pick(&mut datasync_id, "DATASYNC_ID");
                    pick(&mut xsrf_token, "XSRF_TOKEN");
                }
            }
        }
        search_from = after_call;
    }

    if channel_id.is_none() {
        channel_id = non_empty_opt(extract_json_str_prop(html, "CHANNEL_ID"));
    }
    if api_key.is_none() {
        api_key = non_empty_opt(extract_json_str_prop(html, "INNERTUBE_API_KEY"));
    }
    if client_version.is_none() {
        client_version = non_empty_opt(extract_json_str_prop(html, "INNERTUBE_CLIENT_VERSION"));
    }
    if delegated_session_id.is_none() {
        delegated_session_id = non_empty_opt(extract_json_str_prop(html, "DELEGATED_SESSION_ID"));
    }
    if serialized_delegation_context.is_none() {
        serialized_delegation_context = non_empty_opt(extract_json_str_prop(
            html,
            "SERIALIZED_DELEGATION_CONTEXT",
        ));
    }
    if datasync_id.is_none() {
        datasync_id = non_empty_opt(extract_json_str_prop(html, "DATASYNC_ID"));
    }
    if xsrf_token.is_none() {
        xsrf_token = non_empty_opt(extract_json_str_prop(html, "XSRF_TOKEN"));
    }

    Some(StudioWebBootstrap {
        channel_id: channel_id?,
        api_key: api_key?,
        client_version: client_version.unwrap_or_else(|| WEB_CREATOR_FALLBACK_VERSION.to_string()),
        delegated_session_id,
        serialized_delegation_context,
        datasync_id,
        xsrf_token,
    })
}

fn parse_upload_range_end(header: &str) -> Option<u64> {
    let trimmed = header.trim();
    let rest = trimmed
        .strip_prefix("bytes=")
        .or_else(|| trimmed.strip_prefix("BYTES="))
        .or_else(|| {
            trimmed
                .get(..6)
                .filter(|p| p.eq_ignore_ascii_case("bytes="))
                .map(|_| &trimmed[6..])
        })
        .or_else(|| {
            trimmed
                .get(..6)
                .filter(|p| p.eq_ignore_ascii_case("bytes "))
                .map(|_| &trimmed[6..])
        })?
        .trim();
    let range = rest.split(',').next()?.trim();
    let range = range.split('/').next()?.trim();
    let (start_str, end_str) = range.split_once('-')?;
    let start: u64 = start_str.trim().parse().ok()?;
    let end: u64 = end_str.trim().parse().ok()?;
    (end >= start).then_some(end)
}

fn parse_iso8601_duration(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let rest = s.strip_prefix('P')?;
    if rest.is_empty() {
        return None;
    }
    let (date_part, time_part) = match rest.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (rest, None),
    };
    if let Some(tp) = time_part
        && tp.is_empty()
    {
        return None;
    }

    let mut total_secs: u64 = 0;
    let mut parsed_any = false;

    let mut num_buf = String::new();
    for ch in date_part.chars() {
        if ch.is_ascii_digit() {
            num_buf.push(ch);
        } else {
            let n: u64 = num_buf.parse().ok()?;
            num_buf.clear();
            let mult = match ch {
                'Y' => 365 * 86_400,
                'M' => 30 * 86_400,
                'W' => 7 * 86_400,
                'D' => 86_400,
                _ => return None,
            };
            total_secs = total_secs.saturating_add(n.saturating_mul(mult));
            parsed_any = true;
        }
    }
    if !num_buf.is_empty() {
        return None;
    }

    if let Some(tp) = time_part {
        let mut saw_frac = false;
        for ch in tp.chars() {
            if ch.is_ascii_digit() || (ch == '.' && !saw_frac && !num_buf.is_empty()) {
                if ch == '.' {
                    saw_frac = true;
                }
                num_buf.push(ch);
            } else {
                if num_buf.is_empty() {
                    return None;
                }
                let secs_val: u64 = if saw_frac {
                    num_buf.parse::<f64>().ok()?.floor() as u64
                } else {
                    num_buf.parse().ok()?
                };
                num_buf.clear();
                saw_frac = false;
                let mult = match ch {
                    'H' => 3600,
                    'M' => 60,
                    'S' => 1,
                    _ => return None,
                };
                total_secs = total_secs.saturating_add(secs_val.saturating_mul(mult));
                parsed_any = true;
            }
        }
        if !num_buf.is_empty() {
            return None;
        }
    }

    parsed_any.then_some(total_secs)
}

fn json_u64(v: Option<&Value>) -> Option<u64> {
    let val = v?;
    if let Some(n) = val.as_u64() {
        return Some(n);
    }
    if let Some(n) = val.as_i64() {
        return (n >= 0).then_some(n as u64);
    }
    if let Some(f) = val.as_f64() {
        return (f.is_finite() && f >= 0.0).then_some(f.round() as u64);
    }
    val.as_str().and_then(|s| s.trim().parse::<u64>().ok())
}

fn json_i64(v: Option<&Value>) -> Option<i64> {
    let val = v?;
    val.as_i64()
        .or_else(|| val.as_u64().and_then(|u| i64::try_from(u).ok()))
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

fn format_unix_rfc3339(ts: i64) -> Option<String> {
    (ts > 0)
        .then(|| DateTime::from_timestamp(ts, 0))
        .flatten()
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
}

fn parse_publish_at_timestamp(raw: &str) -> Result<i64> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.timestamp());
    }
    if let Ok(ts) = trimmed.parse::<i64>() {
        return Ok(ts);
    }
    Err(YtError::Api(format!(
        "invalid publish_at timestamp `{trimmed}` (expected RFC 3339 e.g. 2026-12-25T15:00:00Z)"
    )))
}

fn pick_data_api_thumbnail(thumbnails: Option<&Value>) -> Option<String> {
    let map = thumbnails?.as_object()?;
    for key in ["maxres", "standard", "high", "medium", "default"] {
        if let Some(url) = map
            .get(key)
            .and_then(|t| t.get("url"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(fix_url(url));
        }
    }
    None
}

fn parse_data_api_video_item(v: &Value) -> Option<StudioVideoItem> {
    let video_id = v
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let snippet = v.get("snippet");
    let status = v.get("status");
    let stats = v.get("statistics");
    let content = v.get("contentDetails");
    let processing = v.get("processingDetails");

    let title = snippet
        .and_then(|s| s.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let description = snippet
        .and_then(|s| s.get("description"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let thumbnail = pick_data_api_thumbnail(snippet.and_then(|s| s.get("thumbnails")));
    let published_text = snippet
        .and_then(|s| s.get("publishedAt"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let tags = snippet
        .and_then(|s| s.get("tags"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let category_id = snippet
        .and_then(|s| s.get("categoryId"))
        .and_then(|c| {
            c.as_str()
                .map(str::to_string)
                .or_else(|| c.as_i64().map(|n| n.to_string()))
        })
        .filter(|s| !s.is_empty());

    let privacy = status
        .and_then(|s| s.get("privacyStatus"))
        .and_then(Value::as_str)
        .map(StudioPrivacy::from_any_str)
        .unwrap_or(StudioPrivacy::Private);
    let publish_at = status
        .and_then(|s| s.get("publishAt"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let made_for_kids = status.and_then(|s| {
        s.get("selfDeclaredMadeForKids")
            .and_then(Value::as_bool)
            .or_else(|| s.get("madeForKids").and_then(Value::as_bool))
    });

    let duration_secs = content
        .and_then(|c| c.get("duration"))
        .and_then(Value::as_str)
        .and_then(parse_iso8601_duration);
    let duration_text = duration_secs.map(format_duration);

    let views = json_u64(stats.and_then(|s| s.get("viewCount"))).unwrap_or(0);
    let likes = json_u64(stats.and_then(|s| s.get("likeCount"))).unwrap_or(0);
    let comments = json_u64(stats.and_then(|s| s.get("commentCount"))).unwrap_or(0);

    let upload_status = status
        .and_then(|s| s.get("uploadStatus"))
        .and_then(Value::as_str);
    let failure_reason = status
        .and_then(|s| s.get("failureReason"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let rejection_reason = status
        .and_then(|s| s.get("rejectionReason"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let processing_status = processing
        .and_then(|p| p.get("processingStatus"))
        .and_then(Value::as_str);

    let status_label = if let Some(r) = rejection_reason {
        Some(format!("Rejected: {r}"))
    } else if let Some(r) = failure_reason {
        Some(format!("Failed: {r}"))
    } else if processing_status == Some("processing") || upload_status == Some("uploaded") {
        Some("Processing".to_string())
    } else if processing_status == Some("failed") || upload_status == Some("failed") {
        Some("Processing failed".to_string())
    } else if publish_at.is_some() {
        Some("Scheduled".to_string())
    } else {
        None
    };

    Some(StudioVideoItem {
        video_id,
        title,
        description,
        thumbnail,
        privacy,
        is_draft: false,
        publish_at,
        published_text,
        duration_secs,
        duration_text,
        views,
        likes,
        comments,
        status_label,
        tags,
        category_id,
        made_for_kids,
        allow_comments: None,
        backend: StudioBackend::DataApiV3,
    })
}

fn parse_studio_web_video_item(v: &Value) -> Option<StudioVideoItem> {
    let video_id = v
        .get("videoId")
        .or_else(|| v.get("encryptedVideoId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();

    let title = v
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let description = v
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let thumbnail = v
        .get("thumbnailDetails")
        .and_then(best_thumb)
        .or_else(|| {
            v.get("thumbnailDetails")
                .and_then(|d| d.get("thumbnailUrl"))
                .and_then(Value::as_str)
                .map(fix_url)
        })
        .or_else(|| v.get("thumbnail").and_then(best_thumb));

    let privacy = v
        .get("privacy")
        .and_then(Value::as_str)
        .or_else(|| v.pointer("/privacyState/privacy").and_then(Value::as_str))
        .map(StudioPrivacy::from_any_str)
        .unwrap_or(StudioPrivacy::Private);

    let draft_str = v
        .get("draftStatus")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_uppercase();
    let is_draft = v.get("isDraft").and_then(Value::as_bool).unwrap_or_else(|| {
        draft_str == "DRAFT"
            || draft_str == "VIDEO_DRAFT_STATUS_DRAFT"
            || draft_str.ends_with("_IS_DRAFT")
    });

    let publish_at = v
        .get("scheduledPublishingDetails")
        .and_then(|s| {
            json_i64(
                s.get("scheduledPublishTimeSeconds")
                    .or_else(|| s.get("publishTimeSeconds")),
            )
            .and_then(format_unix_rfc3339)
            .or_else(|| {
                s.get("publishAt")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_string)
            })
        });

    let published_ts = json_i64(v.get("timePublishedSeconds"))
        .filter(|&ts| ts > 0)
        .or_else(|| json_i64(v.get("timeCreatedSeconds")).filter(|&ts| ts > 0));
    let published_text = published_ts.map(relative_from_ts);

    let duration_secs = json_u64(v.get("lengthSeconds"))
        .or_else(|| json_u64(v.get("approxDurationMs")).map(|ms| ms / 1000));
    let duration_text = duration_secs.map(format_duration);

    let metrics = v.get("metrics");
    let views = json_u64(
        metrics
            .and_then(|m| m.get("viewCount"))
            .or_else(|| v.get("viewCount")),
    )
    .unwrap_or(0);
    let likes = json_u64(
        metrics
            .and_then(|m| m.get("likeCount"))
            .or_else(|| v.get("likeCount")),
    )
    .unwrap_or(0);
    let comments = json_u64(
        metrics
            .and_then(|m| m.get("commentCount"))
            .or_else(|| v.get("commentCount")),
    )
    .unwrap_or(0);

    let raw_status = v
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_uppercase();
    let status_label = if is_draft {
        Some("Draft".to_string())
    } else if raw_status.contains("FAILED") || raw_status.contains("REJECTED") {
        Some("Failed".to_string())
    } else if raw_status.contains("PROCESSING") || raw_status.contains("UPLOAD") {
        Some("Processing".to_string())
    } else if publish_at.is_some() {
        Some("Scheduled".to_string())
    } else {
        None
    };

    let tags = v
        .get("tags")
        .and_then(|t| t.get("tags").or(Some(t)))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    item.as_str()
                        .or_else(|| item.get("value").and_then(Value::as_str))
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();

    let category_id = v
        .get("category")
        .and_then(|c| {
            c.as_str()
                .map(str::to_string)
                .or_else(|| c.as_i64().map(|n| n.to_string()))
                .or_else(|| {
                    c.get("categoryId").and_then(|inner| {
                        inner
                            .as_str()
                            .map(str::to_string)
                            .or_else(|| inner.as_i64().map(|n| n.to_string()))
                    })
                })
        })
        .filter(|s| !s.is_empty());

    let made_for_kids = v.get("audienceRestriction").and_then(|ar| {
        let parse_mfk = |val: &Value| -> Option<bool> {
            if let Some(b) = val.as_bool() {
                return Some(b);
            }
            match val.as_str()?.to_ascii_uppercase().as_str() {
                "MFK_TRUE" | "MADE_FOR_KIDS_TRUE" | "SELF_DECLARED_MFK_TRUE" => Some(true),
                "MFK_FALSE" | "MADE_FOR_KIDS_FALSE" | "SELF_DECLARED_MFK_FALSE" => Some(false),
                _ => None,
            }
        };
        ar.get("madeForKids")
            .and_then(parse_mfk)
            .or_else(|| ar.get("selfDeclaredMadeForKids").and_then(parse_mfk))
    });

    let allow_comments = v
        .get("commentsDisabled")
        .and_then(Value::as_bool)
        .map(|disabled| !disabled)
        .or_else(|| {
            v.pointer("/commentOptions/allowComments")
                .or_else(|| v.pointer("/commentOptions/newAllowComments"))
                .and_then(Value::as_bool)
        });

    Some(StudioVideoItem {
        video_id,
        title,
        description,
        thumbnail,
        privacy,
        is_draft,
        publish_at,
        published_text,
        duration_secs,
        duration_text,
        views,
        likes,
        comments,
        status_label,
        tags,
        category_id,
        made_for_kids,
        allow_comments,
        backend: StudioBackend::StudioWeb,
    })
}

fn studio_video_mask() -> Value {
    json!({
        "videoId": true,
        "title": true,
        "description": true,
        "privacy": true,
        "draftStatus": true,
        "status": true,
        "timeCreatedSeconds": true,
        "timePublishedSeconds": true,
        "lengthSeconds": true,
        "category": true,
        "commentsDisabled": true,
        "thumbnailDetails": { "all": true },
        "metrics": { "all": true },
        "tags": { "all": true },
        "scheduledPublishingDetails": { "all": true },
        "audienceRestriction": { "all": true },
        "statusDetails": { "all": true },
        "responseStatus": { "all": true }
    })
}

async fn read_http_request_target(stream: &mut TcpStream) -> Result<Option<String>> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    let read_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let remaining = read_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n")
                    || buf.windows(2).any(|w| w == b"\n\n")
                    || buf.len() >= 16 * 1024
                {
                    break;
                }
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }
    let req_str = String::from_utf8_lossy(&buf);
    let first_line = req_str.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let _method = parts.next();
    Ok(parts.next().map(str::to_string))
}

async fn write_http_html(stream: &mut TcpStream, status_line: &str, html: &str) {
    let resp = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        html.len(),
        html
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
}

async fn accept_oauth_callback(
    listener: &TcpListener,
    expected_state: &str,
    cancel: &AtomicBool,
) -> Result<String> {
    let deadline = Instant::now() + OAUTH_LOOPBACK_TIMEOUT;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(YtError::AuthFailed("cancelled".into()));
        }
        if Instant::now() >= deadline {
            return Err(YtError::Timeout);
        }

        let accept_res = tokio::time::timeout(OAUTH_POLL_INTERVAL, listener.accept()).await;
        let Ok(accepted) = accept_res else {
            continue;
        };
        let (mut stream, _) = accepted
            .map_err(|e| YtError::AuthFailed(format!("OAuth loopback accept failed: {e}")))?;

        if cancel.load(Ordering::SeqCst) {
            return Err(YtError::AuthFailed("cancelled".into()));
        }

        let Some(target) = read_http_request_target(&mut stream).await? else {
            continue;
        };
        let path = target.split('?').next().unwrap_or("");
        if !path.starts_with("/oauth/callback") {
            let not_found =
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(not_found.as_bytes()).await;
            let _ = stream.flush().await;
            let _ = stream.shutdown().await;
            continue;
        }

        let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
        let mut code = None;
        let mut state = None;
        let mut err_code = None;
        let mut err_desc = None;
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            match k.as_ref() {
                "code" if !v.is_empty() => code = Some(v.into_owned()),
                "state" if !v.is_empty() => state = Some(v.into_owned()),
                "error" if !v.is_empty() => err_code = Some(v.into_owned()),
                "error_description" if !v.is_empty() => err_desc = Some(v.into_owned()),
                _ => {}
            }
        }

        if let Some(err) = err_code {
            write_http_html(
                &mut stream,
                "400 Bad Request",
                "<!doctype html><html><body><h2>YouTube Studio Authorization Failed</h2><p>You can close this window and return to the app.</p></body></html>",
            )
            .await;
            let detail = match err_desc {
                Some(d) => format!("OAuth denied ({err}): {d}"),
                None => format!("OAuth denied: {err}"),
            };
            return Err(YtError::AuthFailed(detail));
        }

        if state.as_deref() != Some(expected_state) {
            write_http_html(
                &mut stream,
                "400 Bad Request",
                "<!doctype html><html><body><h2>Invalid OAuth State</h2><p>Please restart sign-in from the app.</p></body></html>",
            )
            .await;
            return Err(YtError::AuthFailed("OAuth state mismatch".into()));
        }

        let Some(auth_code) = code else {
            write_http_html(
                &mut stream,
                "400 Bad Request",
                "<!doctype html><html><body><h2>Missing Authorization Code</h2><p>Please restart sign-in from the app.</p></body></html>",
            )
            .await;
            return Err(YtError::AuthFailed(
                "OAuth callback did not include authorization code".into(),
            ));
        };

        write_http_html(
            &mut stream,
            "200 OK",
            "<!doctype html><html><body style=\"font-family:sans-serif;text-align:center;padding:48px\"><h2>Connected to YouTube Studio</h2><p>Authorization succeeded. You may close this tab and return to the app.</p><script>window.close();</script></body></html>",
        )
        .await;
        return Ok(auth_code);
    }
}

fn validate_thumbnail_bytes(bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() {
        return Err(YtError::Api("thumbnail image is empty".into()));
    }
    if bytes.len() > MAX_THUMBNAIL_BYTES {
        return Err(YtError::Api(format!(
            "thumbnail exceeds maximum size of {MAX_THUMBNAIL_BYTES} bytes"
        )));
    }
    Ok(())
}

fn copy_json_fields(dst: &mut serde_json::Map<String, Value>, src: &Value, keys: &[&str]) {
    if let Some(obj) = src.as_object() {
        for &k in keys {
            if let Some(v) = obj.get(k) {
                dst.insert(k.to_string(), v.clone());
            }
        }
    }
}

impl YtClient {
    pub fn load_studio_oauth(&self, tokens: Option<StudioOAuthTokens>) {
        *self.inner.studio_oauth.write() = tokens;
    }

    pub fn studio_oauth(&self) -> Option<StudioOAuthTokens> {
        self.inner.studio_oauth.read().clone()
    }

    pub fn has_studio_oauth(&self) -> bool {
        let now = now_unix();
        self.inner.studio_oauth.read().as_ref().is_some_and(|t| {
            !t.client_id.trim().is_empty()
                && (!t.refresh_token.is_empty()
                    || (!t.access_token.is_empty() && t.expires_at > now))
        })
    }

    pub(crate) async fn revoke_studio_oauth_token(&self, tokens: &StudioOAuthTokens) {
        let tok = if !tokens.refresh_token.is_empty() {
            tokens.refresh_token.as_str()
        } else {
            tokens.access_token.as_str()
        };
        if !tok.is_empty() {
            let _ = self
                .http_client()
                .post(GOOGLE_OAUTH_REVOKE_URL)
                .form(&[("token", tok)])
                .send()
                .await;
        }
    }

    pub async fn disconnect_studio_oauth(&self) {
        let prev = self.inner.studio_oauth.write().take();
        self.set_studio_oauth_dirty(true);
        if let Some(tokens) = prev {
            self.revoke_studio_oauth_token(&tokens).await;
        }
    }

    pub async fn start_studio_oauth(
        &self,
        config: StudioOAuthConfig,
    ) -> Result<StudioOAuthPending> {
        let client_id = config.client_id.trim().to_string();
        if client_id.is_empty() {
            return Err(YtError::AuthFailed(
                "Google OAuth client_id is required".into(),
            ));
        }
        let clean_config = StudioOAuthConfig {
            client_id: client_id.clone(),
            client_secret: config.client_secret.trim().to_string(),
        };

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| YtError::AuthFailed(format!("failed to bind loopback listener: {e}")))?;
        let port = listener
            .local_addr()
            .map_err(|e| YtError::AuthFailed(format!("failed to read loopback port: {e}")))?
            .port();
        let redirect_uri = format!("http://127.0.0.1:{port}/oauth/callback");

        let code_verifier = random_token(PKCE_VERIFIER_CHARS, 64);
        let code_challenge = build_pkce_challenge(&code_verifier);
        let state = random_token(STATE_CHARS, 32);

        let mut url = url::Url::parse(GOOGLE_OAUTH_AUTH_URL)
            .map_err(|e| YtError::UnexpectedResponse(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", YT_STUDIO_OAUTH_SCOPE)
            .append_pair("state", &state)
            .append_pair("code_challenge", &code_challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent");

        Ok(StudioOAuthPending {
            listener,
            redirect_uri,
            state,
            code_verifier,
            config: clean_config,
            auth_url: url.to_string(),
        })
    }

    pub async fn finish_studio_oauth(
        &self,
        pending: StudioOAuthPending,
        cancel: Arc<AtomicBool>,
    ) -> Result<StudioOAuthTokens> {
        let code = accept_oauth_callback(&pending.listener, &pending.state, &cancel).await?;
        if cancel.load(Ordering::SeqCst) {
            return Err(YtError::AuthFailed("cancelled".into()));
        }

        let mut form: Vec<(&str, &str)> = vec![
            ("code", &code),
            ("client_id", &pending.config.client_id),
            ("redirect_uri", &pending.redirect_uri),
            ("grant_type", "authorization_code"),
            ("code_verifier", &pending.code_verifier),
        ];
        if !pending.config.client_secret.is_empty() {
            form.push(("client_secret", &pending.config.client_secret));
        }

        let resp = self
            .http_client()
            .post(GOOGLE_OAUTH_TOKEN_URL)
            .form(&form)
            .send()
            .await?;
        let status = resp.status().as_u16();
        let raw = resp.text().await?;
        let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);

        if let Some(err) = v.get("error").and_then(Value::as_str) {
            let desc = v
                .get("error_description")
                .and_then(Value::as_str)
                .unwrap_or("");
            let msg = if desc.is_empty() {
                format!("OAuth token exchange failed: {err}")
            } else {
                format!("OAuth token exchange failed ({err}): {desc}")
            };
            return Err(YtError::AuthFailed(msg));
        }
        if status >= 400 {
            return Err(YtError::HttpStatus {
                status,
                url: GOOGLE_OAUTH_TOKEN_URL.to_string(),
                body: raw.chars().take(300).collect(),
            });
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(YtError::AuthFailed("cancelled".into()));
        }

        let access_token = v
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| YtError::AuthFailed("missing access_token in OAuth response".into()))?
            .to_string();
        let refresh_token = v
            .get("refresh_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let expires_in = v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);

        let (channel_id, channel_title, uploads_playlist_id) = self
            .fetch_data_api_channel_meta_with_token(&access_token)
            .await
            .unwrap_or((None, None, None));

        if cancel.load(Ordering::SeqCst) {
            return Err(YtError::AuthFailed("cancelled".into()));
        }

        let tokens = StudioOAuthTokens {
            client_id: pending.config.client_id,
            client_secret: pending.config.client_secret,
            access_token,
            refresh_token,
            expires_at: now_unix() + expires_in,
            channel_id,
            channel_title,
            uploads_playlist_id,
        };
        *self.inner.studio_oauth.write() = Some(tokens.clone());
        self.set_studio_oauth_dirty(true);
        Ok(tokens)
    }

    pub async fn studio_oauth_access_token(&self) -> Result<String> {
        {
            let guard = self.inner.studio_oauth.read();
            let cur = guard
                .as_ref()
                .ok_or_else(|| YtError::AuthRequired("YouTube Studio OAuth sign-in required".into()))?;
            if !cur.access_token.is_empty() && now_unix() < cur.expires_at - 60 {
                return Ok(cur.access_token.clone());
            }
        }

        let _refresh_guard = self.inner.studio_refresh_lock.lock().await;
        let (auth_gen, cur) = {
            let guard = self.inner.studio_oauth.read();
            let auth_gen = self.auth_generation();
            let cur = guard
                .as_ref()
                .ok_or_else(|| YtError::AuthRequired("YouTube Studio OAuth sign-in required".into()))?
                .clone();
            (auth_gen, cur)
        };
        if !cur.access_token.is_empty() && now_unix() < cur.expires_at - 60 {
            return Ok(cur.access_token);
        }
        if cur.refresh_token.is_empty() {
            if !cur.access_token.is_empty() && now_unix() < cur.expires_at {
                return Ok(cur.access_token);
            }
            return Err(YtError::AuthFailed(
                "missing Studio OAuth refresh token; reconnect Google OAuth".into(),
            ));
        }

        let mut form: Vec<(&str, &str)> = vec![
            ("client_id", &cur.client_id),
            ("refresh_token", &cur.refresh_token),
            ("grant_type", "refresh_token"),
        ];
        if !cur.client_secret.trim().is_empty() {
            form.push(("client_secret", &cur.client_secret));
        }

        let resp = self
            .http_client()
            .post(GOOGLE_OAUTH_TOKEN_URL)
            .form(&form)
            .send()
            .await?;
        let status = resp.status().as_u16();
        let raw = resp.text().await?;
        let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);

        if let Some(tok) = v
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let exp = v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
            let rotated_refresh = v
                .get("refresh_token")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            {
                let mut guard = self.inner.studio_oauth.write();
                if self.auth_generation() == auth_gen {
                    if let Some(tokens) = guard.as_mut() {
                        tokens.access_token = tok.to_string();
                        tokens.expires_at = now_unix() + exp;
                        if let Some(rt) = rotated_refresh {
                            tokens.refresh_token = rt.to_string();
                        }
                    }
                    self.set_studio_oauth_dirty(true);
                }
            }
            return Ok(tok.to_string());
        }

        let err_code = v.get("error").and_then(Value::as_str).unwrap_or("");
        if err_code == "invalid_grant" || status == 401 {
            {
                let mut guard = self.inner.studio_oauth.write();
                if self.auth_generation() == auth_gen {
                    guard.take();
                    self.set_studio_oauth_dirty(true);
                }
            }
            return Err(YtError::AuthFailed(
                "YouTube Studio OAuth authorization was revoked or expired".into(),
            ));
        }
        if !err_code.is_empty() {
            let desc = v
                .get("error_description")
                .and_then(Value::as_str)
                .unwrap_or("");
            let msg = if desc.is_empty() {
                format!("OAuth token refresh failed: {err_code}")
            } else {
                format!("OAuth token refresh failed ({err_code}): {desc}")
            };
            return Err(YtError::AuthFailed(msg));
        }
        Err(YtError::HttpStatus {
            status,
            url: GOOGLE_OAUTH_TOKEN_URL.to_string(),
            body: raw.chars().take(300).collect(),
        })
    }

    async fn refresh_studio_oauth_after_401(&self, failed_token: &str) -> Result<String> {
        {
            let mut guard = self.inner.studio_oauth.write();
            if let Some(tokens) = guard.as_mut()
                && tokens.access_token == failed_token
            {
                tokens.access_token.clear();
                tokens.expires_at = 0;
            }
        }
        self.studio_oauth_access_token().await
    }

    async fn send_data_api_raw(
        &self,
        method: reqwest::Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<(u16, reqwest::header::HeaderMap, String)> {
        let mut token = self.studio_oauth_access_token().await?;
        for attempt in 0..2 {
            let mut req = self
                .http_client()
                .request(method.clone(), url)
                .bearer_auth(&token);
            if let Some(json_body) = body {
                req = req.json(json_body);
            } else if method == reqwest::Method::POST || method == reqwest::Method::PUT {
                req = req.header(reqwest::header::CONTENT_LENGTH, "0");
            }
            let resp = req.send().await?;
            let status = resp.status().as_u16();
            let headers = resp.headers().clone();
            let text_body = resp.text().await?;
            if status == 401 && attempt == 0 {
                token = self.refresh_studio_oauth_after_401(&token).await?;
                continue;
            }
            if status == 401 {
                return Err(YtError::AuthFailed(
                    "Google Data API rejected OAuth token (HTTP 401)".into(),
                ));
            }
            return Ok((status, headers, text_body));
        }
        Err(YtError::AuthFailed(
            "Google Data API rejected OAuth token after refresh".into(),
        ))
    }

    async fn call_data_api_json(
        &self,
        method: reqwest::Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let (status, _, text_body) = self.send_data_api_raw(method, url, body).await?;
        if status >= 400 {
            return Err(YtError::HttpStatus {
                status,
                url: url.to_string(),
                body: text_body.chars().take(300).collect(),
            });
        }
        if text_body.trim().is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&text_body)?)
    }

    async fn fetch_data_api_channel_meta_with_token(
        &self,
        access_token: &str,
    ) -> Result<(Option<String>, Option<String>, Option<String>)> {
        let url = format!("{YT_DATA_API_BASE}/channels?part=snippet,contentDetails&mine=true");
        let resp = self
            .http_client()
            .get(&url)
            .bearer_auth(access_token)
            .send()
            .await?;
        let status = resp.status().as_u16();
        let text_body = resp.text().await?;
        if status >= 400 {
            return Err(YtError::HttpStatus {
                status,
                url,
                body: text_body.chars().take(300).collect(),
            });
        }
        let v: Value = serde_json::from_str(&text_body)?;
        Ok(extract_channel_meta_from_json(&v))
    }

    pub async fn data_api_start_resumable_upload(&self, init: &StudioUploadInit) -> Result<String> {
        let url = format!(
            "{YT_DATA_UPLOAD_BASE}/videos?uploadType=resumable&part=snippet,status"
        );
        let category_id = if init.category_id.trim().is_empty() {
            "22"
        } else {
            init.category_id.trim()
        };
        let mut snippet = serde_json::Map::new();
        snippet.insert("title".into(), json!(init.title));
        snippet.insert("description".into(), json!(init.description));
        snippet.insert("categoryId".into(), json!(category_id));
        if !init.tags.is_empty() {
            snippet.insert("tags".into(), json!(init.tags));
        }

        let publish_at = init
            .publish_at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut status_obj = serde_json::Map::new();
        if let Some(pa) = publish_at {
            status_obj.insert("privacyStatus".into(), json!("private"));
            status_obj.insert("publishAt".into(), json!(pa));
        } else {
            status_obj.insert(
                "privacyStatus".into(),
                json!(init.privacy.as_data_api_str()),
            );
        }
        status_obj.insert("selfDeclaredMadeForKids".into(), json!(init.made_for_kids));

        let body = json!({
            "snippet": Value::Object(snippet),
            "status": Value::Object(status_obj),
        });
        let content_type = if init.mime_type.trim().is_empty() {
            "video/mp4"
        } else {
            init.mime_type.trim()
        };

        let mut token = self.studio_oauth_access_token().await?;
        for attempt in 0..2 {
            let resp = self
                .http_client()
                .post(&url)
                .bearer_auth(&token)
                .header("X-Upload-Content-Length", init.file_size.to_string())
                .header("X-Upload-Content-Type", content_type)
                .json(&body)
                .send()
                .await?;
            let status = resp.status().as_u16();
            if status == 401 && attempt == 0 {
                let _ = resp.bytes().await;
                token = self.refresh_studio_oauth_after_401(&token).await?;
                continue;
            }
            if status == 401 {
                return Err(YtError::AuthFailed(
                    "Google Data API rejected OAuth token (HTTP 401)".into(),
                ));
            }
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let text_body = resp.text().await?;
            if status >= 400 {
                return Err(YtError::HttpStatus {
                    status,
                    url,
                    body: text_body.chars().take(300).collect(),
                });
            }
            return location.ok_or_else(|| {
                YtError::UnexpectedResponse(
                    "missing Location header from Data API resumable upload".into(),
                )
            });
        }
        Err(YtError::AuthFailed(
            "Google Data API rejected OAuth token after refresh".into(),
        ))
    }

    pub async fn data_api_upload_chunk(
        &self,
        session_uri: &str,
        mut chunk: Vec<u8>,
        start: u64,
        total: u64,
        mime_type: &str,
    ) -> Result<StudioChunkResult> {
        if total > 0 && chunk.is_empty() {
            return Err(YtError::Api(
                "upload chunk cannot be empty when total file size is positive".into(),
            ));
        }
        let content_type = if mime_type.trim().is_empty() {
            "application/octet-stream"
        } else {
            mime_type.trim()
        };
        let end = if total > 0 {
            let end = start
                .checked_add(chunk.len() as u64 - 1)
                .ok_or_else(|| YtError::Api("upload chunk offset overflow".into()))?;
            if end >= total {
                return Err(YtError::Api(
                    "upload chunk exceeds declared total file size".into(),
                ));
            }
            Some(end)
        } else {
            None
        };

        let mut token = self.studio_oauth_access_token().await?;
        for attempt in 0..2 {
            let mut req = self
                .http_client()
                .put(session_uri)
                .bearer_auth(&token)
                .header(reqwest::header::CONTENT_TYPE, content_type);
            req = if let Some(end_idx) = end {
                let payload = if attempt == 0 {
                    chunk.clone()
                } else {
                    std::mem::take(&mut chunk)
                };
                req.header(
                    reqwest::header::CONTENT_RANGE,
                    format!("bytes {start}-{end_idx}/{total}"),
                )
                .body(payload)
            } else {
                req.header(reqwest::header::CONTENT_LENGTH, "0")
            };

            let resp = req.send().await?;
            let status = resp.status().as_u16();
            let headers = resp.headers().clone();
            let text_body = resp.text().await?;

            if status == 401 && attempt == 0 {
                token = self.refresh_studio_oauth_after_401(&token).await?;
                continue;
            }
            return parse_resumable_upload_response(session_uri, status, &headers, &text_body);
        }
        Err(YtError::AuthFailed(
            "Google Data API rejected OAuth token after refresh".into(),
        ))
    }

    pub async fn data_api_query_upload_offset(
        &self,
        session_uri: &str,
        total: u64,
    ) -> Result<StudioChunkResult> {
        let mut token = self.studio_oauth_access_token().await?;
        for attempt in 0..2 {
            let resp = self
                .http_client()
                .put(session_uri)
                .bearer_auth(&token)
                .header(reqwest::header::CONTENT_LENGTH, "0")
                .header(reqwest::header::CONTENT_RANGE, format!("bytes */{total}"))
                .send()
                .await?;
            let status = resp.status().as_u16();
            let headers = resp.headers().clone();
            let text_body = resp.text().await?;

            if status == 401 && attempt == 0 {
                token = self.refresh_studio_oauth_after_401(&token).await?;
                continue;
            }
            return parse_resumable_upload_response(session_uri, status, &headers, &text_body);
        }
        Err(YtError::AuthFailed(
            "Google Data API rejected OAuth token after refresh".into(),
        ))
    }

    pub async fn data_api_set_thumbnail(
        &self,
        video_id: &str,
        mut bytes: Vec<u8>,
        mime_type: &str,
    ) -> Result<String> {
        validate_thumbnail_bytes(&bytes)?;
        let mut url = url::Url::parse(&format!("{YT_DATA_UPLOAD_BASE}/thumbnails/set"))
            .map_err(|e| YtError::UnexpectedResponse(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("videoId", video_id)
            .append_pair("uploadType", "media");
        let url_str = url.to_string();
        let content_type = if mime_type.trim().is_empty() {
            "image/jpeg"
        } else {
            mime_type.trim()
        };

        let mut token = self.studio_oauth_access_token().await?;
        for attempt in 0..2 {
            let payload = if attempt == 0 {
                bytes.clone()
            } else {
                std::mem::take(&mut bytes)
            };
            let resp = self
                .http_client()
                .post(&url_str)
                .bearer_auth(&token)
                .header(reqwest::header::CONTENT_TYPE, content_type)
                .body(payload)
                .send()
                .await?;
            let status = resp.status().as_u16();
            let text_body = resp.text().await?;
            if status == 401 && attempt == 0 {
                token = self.refresh_studio_oauth_after_401(&token).await?;
                continue;
            }
            if status == 401 {
                return Err(YtError::AuthFailed(
                    "Google Data API rejected OAuth token (HTTP 401)".into(),
                ));
            }
            if status >= 400 {
                return Err(YtError::HttpStatus {
                    status,
                    url: url_str,
                    body: text_body.chars().take(300).collect(),
                });
            }
            let v: Value = serde_json::from_str(&text_body)?;
            let thumb_url = v
                .get("items")
                .and_then(Value::as_array)
                .and_then(|items| items.first())
                .and_then(|thumbs| pick_data_api_thumbnail(Some(thumbs)))
                .unwrap_or_default();
            return Ok(thumb_url);
        }
        Err(YtError::AuthFailed(
            "Google Data API rejected OAuth token after refresh".into(),
        ))
    }

    async fn ensure_data_api_uploads_playlist(&self) -> Result<Option<String>> {
        if let Some(pl) = self
            .inner
            .studio_oauth
            .read()
            .as_ref()
            .and_then(|t| t.uploads_playlist_id.as_ref())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            return Ok(Some(pl));
        }

        let auth_gen = self.auth_generation();
        let url = format!("{YT_DATA_API_BASE}/channels?part=snippet,contentDetails&mine=true");
        let v = self
            .call_data_api_json(reqwest::Method::GET, &url, None)
            .await?;
        let (ch_id, ch_title, uploads_id) = extract_channel_meta_from_json(&v);
        if ch_id.is_some() || ch_title.is_some() || uploads_id.is_some() {
            let mut guard = self.inner.studio_oauth.write();
            if self.auth_generation() == auth_gen {
                if let Some(tokens) = guard.as_mut() {
                    if ch_id.is_some() {
                        tokens.channel_id = ch_id;
                    }
                    if ch_title.is_some() {
                        tokens.channel_title = ch_title;
                    }
                    if uploads_id.is_some() {
                        tokens.uploads_playlist_id = uploads_id.clone();
                    }
                }
                self.set_studio_oauth_dirty(true);
            }
        }
        Ok(uploads_id)
    }

    pub async fn data_api_list_videos(
        &self,
        page_token: Option<&str>,
    ) -> Result<StudioVideoListPage> {
        let Some(uploads_id) = self.ensure_data_api_uploads_playlist().await? else {
            return Ok(StudioVideoListPage {
                items: Vec::new(),
                next_page_token: None,
                backend: StudioBackend::DataApiV3,
            });
        };

        let mut pl_url = url::Url::parse(&format!("{YT_DATA_API_BASE}/playlistItems"))
            .map_err(|e| YtError::UnexpectedResponse(e.to_string()))?;
        {
            let mut qp = pl_url.query_pairs_mut();
            qp.append_pair("part", "contentDetails")
                .append_pair("maxResults", "25")
                .append_pair("playlistId", &uploads_id);
            if let Some(pt) = page_token.map(str::trim).filter(|s| !s.is_empty()) {
                qp.append_pair("pageToken", pt);
            }
        }
        let pl_url_str = pl_url.to_string();
        let (status, _, text_body) = self
            .send_data_api_raw(reqwest::Method::GET, &pl_url_str, None)
            .await?;
        if status == 404 {
            return Ok(StudioVideoListPage {
                items: Vec::new(),
                next_page_token: None,
                backend: StudioBackend::DataApiV3,
            });
        }
        if status >= 400 {
            return Err(YtError::HttpStatus {
                status,
                url: pl_url_str,
                body: text_body.chars().take(300).collect(),
            });
        }

        let pl_json: Value = serde_json::from_str(&text_body)?;
        let next_page_token = pl_json
            .get("nextPageToken")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let video_ids: Vec<String> = pl_json
            .get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.pointer("/contentDetails/videoId").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        if video_ids.is_empty() {
            return Ok(StudioVideoListPage {
                items: Vec::new(),
                next_page_token,
                backend: StudioBackend::DataApiV3,
            });
        }

        let mut videos_url = url::Url::parse(&format!("{YT_DATA_API_BASE}/videos"))
            .map_err(|e| YtError::UnexpectedResponse(e.to_string()))?;
        videos_url
            .query_pairs_mut()
            .append_pair(
                "part",
                "snippet,status,statistics,contentDetails,processingDetails",
            )
            .append_pair("id", &video_ids.join(","));
        let videos_json = self
            .call_data_api_json(reqwest::Method::GET, videos_url.as_str(), None)
            .await?;

        let mut by_id: HashMap<String, StudioVideoItem> = videos_json
            .get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(parse_data_api_video_item)
                    .map(|item| (item.video_id.clone(), item))
                    .collect()
            })
            .unwrap_or_default();

        let ordered = video_ids
            .iter()
            .filter_map(|id| by_id.remove(id))
            .collect();

        Ok(StudioVideoListPage {
            items: ordered,
            next_page_token,
            backend: StudioBackend::DataApiV3,
        })
    }

    pub async fn data_api_get_video(&self, video_id: &str) -> Result<StudioVideoItem> {
        let mut url = url::Url::parse(&format!("{YT_DATA_API_BASE}/videos"))
            .map_err(|e| YtError::UnexpectedResponse(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair(
                "part",
                "snippet,status,statistics,contentDetails,processingDetails",
            )
            .append_pair("id", video_id);
        let v = self
            .call_data_api_json(reqwest::Method::GET, url.as_str(), None)
            .await?;
        v.get("items")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(parse_data_api_video_item)
            .ok_or_else(|| YtError::Api(format!("Video `{video_id}` not found")))
    }

    pub async fn data_api_update_video(
        &self,
        video_id: &str,
        update: &StudioVideoMetadataUpdate,
    ) -> Result<StudioVideoItem> {
        if let Some(thumb) = &update.thumbnail_bytes {
            validate_thumbnail_bytes(thumb)?;
        }
        let has_metadata_changes = update.title.is_some()
            || update.description.is_some()
            || update.tags.is_some()
            || update.category_id.is_some()
            || update.privacy.is_some()
            || update.made_for_kids.is_some()
            || update.publish_at.is_some()
            || update.clear_publish_at
            || update.clear_draft;

        if has_metadata_changes || update.thumbnail_bytes.is_none() {
            let mut get_url = url::Url::parse(&format!("{YT_DATA_API_BASE}/videos"))
                .map_err(|e| YtError::UnexpectedResponse(e.to_string()))?;
            get_url
                .query_pairs_mut()
                .append_pair("part", "snippet,status")
                .append_pair("id", video_id);
            let cur = self
                .call_data_api_json(reqwest::Method::GET, get_url.as_str(), None)
                .await?;
            let existing = cur
                .get("items")
                .and_then(Value::as_array)
                .and_then(|items| items.first())
                .ok_or_else(|| YtError::Api(format!("Video `{video_id}` not found")))?;

            let existing_snippet = existing.get("snippet").cloned().unwrap_or_else(|| json!({}));
            let existing_status = existing.get("status").cloned().unwrap_or_else(|| json!({}));

            let mut next_snippet = serde_json::Map::new();
            copy_json_fields(
                &mut next_snippet,
                &existing_snippet,
                &["defaultLanguage", "defaultAudioLanguage"],
            );
            let title = update
                .title
                .as_deref()
                .or_else(|| existing_snippet.get("title").and_then(Value::as_str))
                .unwrap_or("");
            let description = update
                .description
                .as_deref()
                .or_else(|| existing_snippet.get("description").and_then(Value::as_str))
                .unwrap_or("");
            let category_id = update
                .category_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    existing_snippet
                        .get("categoryId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("22");
            next_snippet.insert("title".into(), json!(title));
            next_snippet.insert("description".into(), json!(description));
            next_snippet.insert("categoryId".into(), json!(category_id));
            if let Some(tags) = &update.tags {
                next_snippet.insert("tags".into(), json!(tags));
            } else if let Some(existing_tags) = existing_snippet.get("tags") {
                next_snippet.insert("tags".into(), existing_tags.clone());
            }

            let mut next_status = serde_json::Map::new();
            copy_json_fields(
                &mut next_status,
                &existing_status,
                &["embeddable", "license", "publicStatsViewable"],
            );

            let effective_publish_at = if update.clear_publish_at {
                None
            } else if let Some(pa) = update
                .publish_at
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(pa.to_string())
            } else {
                existing_status
                    .get("publishAt")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };

            let privacy_str = if let Some(pa) = effective_publish_at {
                next_status.insert("publishAt".into(), json!(pa));
                "private"
            } else if let Some(p) = update.privacy {
                p.as_data_api_str()
            } else {
                existing_status
                    .get("privacyStatus")
                    .and_then(Value::as_str)
                    .unwrap_or("private")
            };
            next_status.insert("privacyStatus".into(), json!(privacy_str));

            let mfk = update.made_for_kids.or_else(|| {
                existing_status
                    .get("selfDeclaredMadeForKids")
                    .and_then(Value::as_bool)
                    .or_else(|| existing_status.get("madeForKids").and_then(Value::as_bool))
            });
            if let Some(val) = mfk {
                next_status.insert("selfDeclaredMadeForKids".into(), json!(val));
            }

            let put_url = format!("{YT_DATA_API_BASE}/videos?part=snippet,status");
            let put_body = json!({
                "id": video_id,
                "snippet": Value::Object(next_snippet),
                "status": Value::Object(next_status),
            });
            self.call_data_api_json(reqwest::Method::PUT, &put_url, Some(&put_body))
                .await?;
        }

        if let Some(thumb) = &update.thumbnail_bytes {
            let mime = update
                .thumbnail_mime
                .as_deref()
                .unwrap_or("image/jpeg");
            self.data_api_set_thumbnail(video_id, thumb.clone(), mime)
                .await?;
        }

        self.data_api_get_video(video_id).await
    }

    pub async fn data_api_delete_video(&self, video_id: &str) -> Result<()> {
        let mut url = url::Url::parse(&format!("{YT_DATA_API_BASE}/videos"))
            .map_err(|e| YtError::UnexpectedResponse(e.to_string()))?;
        url.query_pairs_mut().append_pair("id", video_id);
        let (status, _, text_body) = self
            .send_data_api_raw(reqwest::Method::DELETE, url.as_str(), None)
            .await?;
        if status >= 400 {
            return Err(YtError::HttpStatus {
                status,
                url: url.to_string(),
                body: text_body.chars().take(300).collect(),
            });
        }
        Ok(())
    }

    pub async fn data_api_list_categories(
        &self,
        region: &str,
    ) -> Result<Vec<StudioVideoCategory>> {
        if !self.has_studio_oauth() {
            return Ok(default_video_categories());
        }
        let region_code = effective_gl(region).unwrap_or("US");
        let lang = self.config().language;
        let mut url = url::Url::parse(&format!("{YT_DATA_API_BASE}/videoCategories"))
            .map_err(|e| YtError::UnexpectedResponse(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("part", "snippet")
            .append_pair("regionCode", region_code)
            .append_pair("hl", &lang);

        let Ok(v) = self
            .call_data_api_json(reqwest::Method::GET, url.as_str(), None)
            .await
        else {
            return Ok(default_video_categories());
        };
        let cats: Vec<StudioVideoCategory> = v
            .get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|item| {
                        item.pointer("/snippet/assignable")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                    })
                    .filter_map(|item| {
                        let id = item.get("id").and_then(Value::as_str)?.trim();
                        let title = item.pointer("/snippet/title").and_then(Value::as_str)?.trim();
                        (!id.is_empty() && !title.is_empty()).then(|| StudioVideoCategory {
                            id: id.to_string(),
                            title: title.to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        if cats.is_empty() {
            Ok(default_video_categories())
        } else {
            Ok(cats)
        }
    }

    pub(crate) async fn studio_web_bootstrap(&self) -> Result<StudioWebBootstrap> {
        let (auth_gen, cookie_hdr, session_index) = {
            let auth = self.inner.auth.read();
            let auth_gen = self.auth_generation();
            let web = auth
                .web
                .as_ref()
                .filter(|w| has_valid_web_cookies(&w.cookies))
                .ok_or_else(|| {
                    YtError::AuthRequired("web sign-in required for YouTube Studio".into())
                })?;
            (auth_gen, format_cookie_header(&web.cookies), web.session_index)
        };

        if let Some((fetched_at, boot)) = self.inner.studio_bootstrap.read().as_ref()
            && fetched_at.elapsed() < STUDIO_BOOTSTRAP_TTL
        {
            return Ok(boot.clone());
        }

        let url = if session_index > 0 {
            format!("{STUDIO_ORIGIN}/?authuser={session_index}")
        } else {
            format!("{STUDIO_ORIGIN}/")
        };
        let resp = self
            .http_client()
            .get(&url)
            .header(reqwest::header::USER_AGENT, BROWSER_UA)
            .header(reqwest::header::COOKIE, cookie_hdr)
            .header(
                reqwest::header::ACCEPT,
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header(reqwest::header::REFERER, "https://www.youtube.com/")
            .send()
            .await?;

        let status = resp.status().as_u16();
        let final_url = resp.url().to_string();
        let html = resp.text().await?;
        if status == 401 || status == 403 {
            return Err(YtError::AuthFailed(format!(
                "YouTube Studio refused browser credentials (HTTP {status})"
            )));
        }
        if status >= 400 {
            return Err(YtError::HttpStatus {
                status,
                url,
                body: html.chars().take(300).collect(),
            });
        }
        if final_url.contains("accounts.google.com") {
            return Err(YtError::AuthFailed(
                "YouTube Studio session expired; reconnect browser cookies".into(),
            ));
        }

        let Some(boot) = parse_studio_bootstrap_html(&html) else {
            if html.contains("accounts.google.com/ServiceLogin")
                || html.contains("accounts.google.com/v3/signin")
            {
                return Err(YtError::AuthFailed(
                    "YouTube Studio session is not signed in".into(),
                ));
            }
            return Err(YtError::UnexpectedResponse(
                "missing YouTube Studio bootstrap configuration".into(),
            ));
        };

        tracing::debug!(
            channel_id = %boot.channel_id,
            has_xsrf = boot.xsrf_token.is_some(),
            "fetched YouTube Studio bootstrap"
        );
        {
            let mut guard = self.inner.studio_bootstrap.write();
            if self.auth_generation() == auth_gen {
                *guard = Some((Instant::now(), boot.clone()));
            }
        }
        Ok(boot)
    }

    pub async fn call_studio_web(&self, endpoint: &str, mut body: Value) -> Result<Value> {
        let boot = self.studio_web_bootstrap().await?;
        let (auth_gen, web, active_page_id) = {
            let auth = self.inner.auth.read();
            let auth_gen = self.auth_generation();
            let web = auth
                .web
                .clone()
                .filter(|w| has_valid_web_cookies(&w.cookies))
                .ok_or_else(|| {
                    YtError::AuthRequired("web sign-in required for YouTube Studio".into())
                })?;
            (auth_gen, web, auth.active_page_id.clone())
        };

        let cookie = format_cookie_header(&web.cookies);
        let boot_uid = boot
            .datasync_id
            .as_deref()
            .and_then(|ds| parse_datasync_id(ds).1);
        let uid = web.user_session_id.as_deref().or(boot_uid.as_deref());
        let authorization = build_sapisidhash_header(&web.cookies, STUDIO_ORIGIN, now_unix(), uid)
            .ok_or_else(|| YtError::AuthRequired("missing SAPISID cookie".into()))?;

        let page_id = active_page_id
            .as_deref()
            .or(boot.delegated_session_id.as_deref())
            .or(web.channel_syncid.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let cfg = self.config();
        let mut client = json!({
            "clientName": "WEB_CREATOR",
            "clientVersion": boot.client_version,
            "hl": cfg.language,
        });
        if let Some(gl) = effective_gl(&cfg.region) {
            client["gl"] = json!(gl);
        }

        let mut user = serde_json::Map::new();
        if let Some(pid) = page_id {
            user.insert("onBehalfOfUser".into(), json!(pid));
        }
        if let Some(serialized) = boot.serialized_delegation_context.as_deref() {
            user.insert("serializedDelegationContext".into(), json!(serialized));
        }
        user.insert(
            "delegationContext".into(),
            json!({
                "externalChannelId": boot.channel_id,
            }),
        );

        body["context"] = json!({
            "client": client,
            "user": Value::Object(user),
        });

        let clean_ep = endpoint.trim_start_matches('/');
        let mut url = url::Url::parse(&format!("{STUDIO_INNERTUBE_BASE}/{clean_ep}"))
            .map_err(|e| YtError::UnexpectedResponse(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("alt", "json")
            .append_pair("key", &boot.api_key);
        let url_str = url.to_string();

        let mut req = self
            .http_client()
            .post(&url_str)
            .header(reqwest::header::COOKIE, cookie)
            .header(reqwest::header::AUTHORIZATION, authorization)
            .header("Origin", STUDIO_ORIGIN)
            .header("X-Origin", STUDIO_ORIGIN)
            .header(reqwest::header::REFERER, format!("{STUDIO_ORIGIN}/"))
            .header("X-Goog-AuthUser", web.session_index.to_string())
            .header("X-Youtube-Bootstrap-Logged-In", "true")
            .header("X-YouTube-Client-Name", "62")
            .header("X-YouTube-Client-Version", &boot.client_version);
        if let Some(pid) = page_id {
            req = req.header("X-Goog-PageId", pid);
        }

        let resp = req.json(&body).send().await?;
        let status = resp.status().as_u16();
        let text_body = resp.text().await?;
        if status == 401 || status == 403 {
            let mut guard = self.inner.studio_bootstrap.write();
            if self.auth_generation() == auth_gen {
                guard.take();
            }
            return Err(YtError::AuthFailed(format!(
                "YouTube Studio rejected the browser session (HTTP {status}). Reconnect or try again."
            )));
        }
        if status >= 400 {
            return Err(YtError::HttpStatus {
                status,
                url: url_str,
                body: text_body.chars().take(300).collect(),
            });
        }
        let v: Value = serde_json::from_str(&text_body)?;
        if let Err(err) = check_innertube_error(&v) {
            if matches!(err, YtError::AuthFailed(_)) {
                let mut guard = self.inner.studio_bootstrap.write();
                if self.auth_generation() == auth_gen {
                    guard.take();
                }
            }
            return Err(err);
        }
        Ok(v)
    }

    pub async fn studio_web_list_videos(
        &self,
        page_token: Option<&str>,
    ) -> Result<StudioVideoListPage> {
        let boot = self.studio_web_bootstrap().await?;
        let mut body = json!({
            "filter": {
                "channelIdIs": {
                    "value": boot.channel_id,
                }
            },
            "order": "VIDEO_ORDER_DISPLAY_TIME_DESC",
            "pageSize": 30,
            "mask": studio_video_mask(),
        });
        if let Some(pt) = page_token.map(str::trim).filter(|s| !s.is_empty()) {
            body["pageToken"] = json!(pt);
        }

        let v = self
            .call_studio_web("creator/list_creator_videos", body)
            .await?;
        let items = v
            .get("videos")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(parse_studio_web_video_item).collect())
            .unwrap_or_default();
        let next_page_token = v
            .get("nextPageToken")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        Ok(StudioVideoListPage {
            items,
            next_page_token,
            backend: StudioBackend::StudioWeb,
        })
    }

    pub async fn studio_web_get_video(&self, video_id: &str) -> Result<StudioVideoItem> {
        let body = json!({
            "videoIds": [video_id],
            "mask": studio_video_mask(),
        });
        let v = self
            .call_studio_web("creator/get_creator_videos", body)
            .await?;
        v.get("videos")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(parse_studio_web_video_item)
            .ok_or_else(|| YtError::Api(format!("Video `{video_id}` not found in YouTube Studio")))
    }

    pub async fn studio_web_update_video(
        &self,
        video_id: &str,
        update: &StudioVideoMetadataUpdate,
    ) -> Result<StudioVideoItem> {
        if let Some(bytes) = &update.thumbnail_bytes {
            validate_thumbnail_bytes(bytes)?;
        }

        let mut body = serde_json::Map::new();
        body.insert("encryptedVideoId".into(), json!(video_id));
        body.insert("videoReadMask".into(), studio_video_mask());

        if let Some(title) = &update.title {
            body.insert("title".into(), json!({ "newTitle": title }));
        }
        if let Some(description) = &update.description {
            body.insert(
                "description".into(),
                json!({
                    "newDescription": description,
                    "shouldSegment": true,
                }),
            );
        }
        if let Some(tags) = &update.tags {
            body.insert(
                "tags".into(),
                json!({
                    "newTags": tags,
                    "shouldSegment": true,
                }),
            );
        }
        if let Some(cat_str) = update
            .category_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let cat_id: i32 = cat_str
                .parse()
                .map_err(|_| YtError::Api(format!("invalid category id `{cat_str}`")))?;
            body.insert("category".into(), json!({ "newCategoryId": cat_id }));
        }

        if update.clear_publish_at {
            body.insert("scheduledPublishing".into(), json!({ "remove": {} }));
            if let Some(privacy) = update.privacy {
                body.insert(
                    "privacyState".into(),
                    json!({ "newPrivacy": privacy.as_studio_str() }),
                );
            }
        } else if let Some(pa) = update
            .publish_at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let time_sec = parse_publish_at_timestamp(pa)?;
            let target_privacy = match update.privacy {
                Some(StudioPrivacy::Unlisted) => "UNLISTED",
                _ => "PUBLIC",
            };
            body.insert("privacyState".into(), json!({ "newPrivacy": "PRIVATE" }));
            body.insert(
                "scheduledPublishing".into(),
                json!({
                    "set": {
                        "privacy": target_privacy,
                        "timeSec": time_sec.to_string(),
                    }
                }),
            );
        } else if let Some(privacy) = update.privacy {
            body.insert(
                "privacyState".into(),
                json!({ "newPrivacy": privacy.as_studio_str() }),
            );
        }

        if update.clear_draft {
            body.insert(
                "draftState".into(),
                json!({ "operation": "NO_LONGER_A_DRAFT" }),
            );
        }
        if let Some(mfk) = update.made_for_kids {
            body.insert(
                "madeForKids".into(),
                json!({
                    "operation": 1,
                    "newMfk": if mfk { 1 } else { 2 },
                }),
            );
        }
        if let Some(allow) = update.allow_comments {
            body.insert(
                "commentOptions".into(),
                json!({ "newAllowComments": allow }),
            );
        }
        if let Some(bytes) = &update.thumbnail_bytes {
            let mime = update
                .thumbnail_mime
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("image/jpeg");
            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            body.insert(
                "videoStill".into(),
                json!({
                    "operation": "UPLOAD_CUSTOM_THUMBNAIL",
                    "image": {
                        "dataUri": format!("data:{mime};base64,{b64}"),
                    }
                }),
            );
        }

        let resp = self
            .call_studio_web("video_manager/metadata_update", Value::Object(body))
            .await?;
        if let Some(code) = resp
            .pointer("/overallResult/resultCode")
            .and_then(Value::as_str)
        {
            let upper = code.to_ascii_uppercase();
            if upper.contains("FAIL") || upper.contains("ERROR") || upper.contains("INVALID") {
                return Err(YtError::Api(format!(
                    "YouTube Studio rejected metadata update ({code})"
                )));
            }
        }

        self.studio_web_get_video(video_id).await
    }

    pub async fn studio_web_delete_video(&self, video_id: &str) -> Result<()> {
        let resp = self
            .call_studio_web("video/delete", json!({ "encryptedVideoId": video_id }))
            .await?;
        if resp.get("deleted").and_then(Value::as_bool) == Some(false) {
            return Err(YtError::Api(format!(
                "YouTube Studio refused to delete video `{video_id}`"
            )));
        }
        Ok(())
    }

    pub async fn studio_list_videos(
        &self,
        page_token: Option<&str>,
    ) -> Result<StudioVideoListPage> {
        if self.has_studio_oauth() {
            self.data_api_list_videos(page_token).await
        } else if self.has_web_auth() {
            self.studio_web_list_videos(page_token).await
        } else {
            Err(YtError::AuthRequired(
                "Connect Google OAuth or browser cookies to access YouTube Studio".into(),
            ))
        }
    }

    pub async fn studio_get_video(&self, video_id: &str) -> Result<StudioVideoItem> {
        if self.has_studio_oauth() {
            self.data_api_get_video(video_id).await
        } else if self.has_web_auth() {
            self.studio_web_get_video(video_id).await
        } else {
            Err(YtError::AuthRequired(
                "Connect Google OAuth or browser cookies to access YouTube Studio".into(),
            ))
        }
    }

    pub async fn studio_update_video(
        &self,
        video_id: &str,
        update: &StudioVideoMetadataUpdate,
    ) -> Result<StudioVideoItem> {
        if self.has_studio_oauth() {
            self.data_api_update_video(video_id, update).await
        } else if self.has_web_auth() {
            self.studio_web_update_video(video_id, update).await
        } else {
            Err(YtError::AuthRequired(
                "Connect Google OAuth or browser cookies to access YouTube Studio".into(),
            ))
        }
    }

    pub async fn studio_delete_video(&self, video_id: &str) -> Result<()> {
        if self.has_studio_oauth() {
            self.data_api_delete_video(video_id).await
        } else if self.has_web_auth() {
            self.studio_web_delete_video(video_id).await
        } else {
            Err(YtError::AuthRequired(
                "Connect Google OAuth or browser cookies to access YouTube Studio".into(),
            ))
        }
    }

    pub async fn studio_categories(&self) -> Result<Vec<StudioVideoCategory>> {
        let region = self.config().region;
        if self.has_studio_oauth() {
            self.data_api_list_categories(&region).await
        } else {
            Ok(default_video_categories())
        }
    }

    pub fn studio_web_upload_url(&self) -> &'static str {
        "https://www.youtube.com/upload"
    }
}

fn extract_channel_meta_from_json(v: &Value) -> (Option<String>, Option<String>, Option<String>) {
    let Some(item) = v
        .get("items")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
    else {
        return (None, None, None);
    };
    let channel_id = item
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let channel_title = item
        .pointer("/snippet/title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let uploads_playlist_id = item
        .pointer("/contentDetails/relatedPlaylists/uploads")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (channel_id, channel_title, uploads_playlist_id)
}

fn parse_resumable_upload_response(
    session_uri: &str,
    status: u16,
    headers: &reqwest::header::HeaderMap,
    text_body: &str,
) -> Result<StudioChunkResult> {
    match status {
        308 => {
            let uploaded_bytes = headers
                .get(reqwest::header::RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_upload_range_end)
                .map(|end| end.saturating_add(1))
                .unwrap_or(0);
            Ok(StudioChunkResult::Uploading { uploaded_bytes })
        }
        200 | 201 => {
            let v: Value = serde_json::from_str(text_body)?;
            let video_id = v
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    YtError::UnexpectedResponse(
                        "missing video id in completed upload response".into(),
                    )
                })?;
            Ok(StudioChunkResult::Completed { video_id })
        }
        401 => Err(YtError::AuthFailed(
            "Google Data API rejected OAuth token (HTTP 401)".into(),
        )),
        404 | 410 => Err(YtError::Api("Upload session expired".into())),
        _ => Err(YtError::HttpStatus {
            status,
            url: session_uri.to_string(),
            body: text_body.chars().take(300).collect(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso8601_duration_parses_standard_and_rejects_invalid() {
        assert_eq!(parse_iso8601_duration("PT0S"), Some(0));
        assert_eq!(parse_iso8601_duration("P0D"), Some(0));
        assert_eq!(parse_iso8601_duration("PT45S"), Some(45));
        assert_eq!(parse_iso8601_duration("PT15M33S"), Some(933));
        assert_eq!(parse_iso8601_duration("PT1H2M3S"), Some(3723));
        assert_eq!(parse_iso8601_duration("PT12.9S"), Some(12));
        assert_eq!(parse_iso8601_duration("P1DT2H3M4S"), Some(93_784));
        assert_eq!(parse_iso8601_duration("P2W"), Some(14 * 86_400));
        assert_eq!(parse_iso8601_duration(""), None);
        assert_eq!(parse_iso8601_duration("P"), None);
        assert_eq!(parse_iso8601_duration("PT"), None);
        assert_eq!(parse_iso8601_duration("15M"), None);
        assert_eq!(parse_iso8601_duration("PTabcS"), None);
    }

    #[test]
    fn upload_range_end_parses_308_range_headers() {
        assert_eq!(parse_upload_range_end("bytes=0-262143"), Some(262_143));
        assert_eq!(parse_upload_range_end("bytes=0-0"), Some(0));
        assert_eq!(parse_upload_range_end("BYTES=10-99"), Some(99));
        assert_eq!(parse_upload_range_end("bytes 0-511"), Some(511));
        assert_eq!(parse_upload_range_end("bytes=50-10"), None);
        assert_eq!(parse_upload_range_end(""), None);
        assert_eq!(parse_upload_range_end("none"), None);
    }

    #[test]
    fn studio_bootstrap_html_parses_ytcfg_fields() {
        let html = r#"
        <html><head><script>
        ytcfg.set({"INNERTUBE_API_KEY":"AIzaTestKey123","INNERTUBE_CLIENT_VERSION":"1.20260101.00.00"});
        window.ytcfg.set({
            "CHANNEL_ID": "UCstudio12345",
            "DELEGATED_SESSION_ID": "10987654321",
            "SERIALIZED_DELEGATION_CONTEXT": "Cg0KCzEwOTg3NjU0MzIx",
            "DATASYNC_ID": "ch_sync||user_sess_99",
            "XSRF_TOKEN": "xsrf_abc_xyz"
        });
        </script></head></html>
        "#;
        let boot = parse_studio_bootstrap_html(html).expect("bootstrap should parse");
        assert_eq!(boot.channel_id, "UCstudio12345");
        assert_eq!(boot.api_key, "AIzaTestKey123");
        assert_eq!(boot.client_version, "1.20260101.00.00");
        assert_eq!(boot.delegated_session_id.as_deref(), Some("10987654321"));
        assert_eq!(
            boot.serialized_delegation_context.as_deref(),
            Some("Cg0KCzEwOTg3NjU0MzIx")
        );
        assert_eq!(boot.datasync_id.as_deref(), Some("ch_sync||user_sess_99"));
        assert_eq!(boot.xsrf_token.as_deref(), Some("xsrf_abc_xyz"));

        let minimal = r#"<script>ytcfg.set({"CHANNEL_ID":"UCmin","INNERTUBE_API_KEY":"KeyMin"});</script>"#;
        let boot_min = parse_studio_bootstrap_html(minimal).expect("minimal bootstrap parses");
        assert_eq!(boot_min.client_version, WEB_CREATOR_FALLBACK_VERSION);

        let missing_channel = r#"<script>ytcfg.set({"INNERTUBE_API_KEY":"KeyOnly"});</script>"#;
        assert_eq!(parse_studio_bootstrap_html(missing_channel), None);
    }

    #[test]
    fn studio_web_video_item_parses_full_creator_payload() {
        let raw = json!({
            "videoId": "abcDEF12345",
            "title": "My Draft Upload",
            "description": "Detailed video notes",
            "privacy": "VIDEO_PRIVACY_UNLISTED",
            "draftStatus": "VIDEO_DRAFT_STATUS_DRAFT",
            "status": "VIDEO_STATUS_PROCESSED",
            "timePublishedSeconds": "1700000000",
            "lengthSeconds": "125",
            "category": 28,
            "commentsDisabled": false,
            "tags": { "tags": ["rust", "youtube"] },
            "metrics": {
                "viewCount": "4200",
                "likeCount": "315",
                "commentCount": "19"
            },
            "audienceRestriction": {
                "madeForKids": "MFK_FALSE"
            },
            "scheduledPublishingDetails": {
                "scheduledPublishTimeSeconds": "1798761600"
            },
            "thumbnailDetails": {
                "thumbnails": [
                    { "url": "//i.ytimg.com/vi/abcDEF12345/hqdefault.jpg", "width": 480, "height": 360 }
                ]
            }
        });

        let item = parse_studio_web_video_item(&raw).expect("creator video should parse");
        assert_eq!(item.video_id, "abcDEF12345");
        assert_eq!(item.title, "My Draft Upload");
        assert_eq!(item.description, "Detailed video notes");
        assert_eq!(item.privacy, StudioPrivacy::Unlisted);
        assert!(item.is_draft);
        assert_eq!(item.status_label.as_deref(), Some("Draft"));
        assert_eq!(item.duration_secs, Some(125));
        assert_eq!(item.duration_text.as_deref(), Some("2:05"));
        assert_eq!(item.views, 4200);
        assert_eq!(item.likes, 315);
        assert_eq!(item.comments, 19);
        assert_eq!(item.tags, vec!["rust".to_string(), "youtube".to_string()]);
        assert_eq!(item.category_id.as_deref(), Some("28"));
        assert_eq!(item.made_for_kids, Some(false));
        assert_eq!(item.allow_comments, Some(true));
        assert_eq!(
            item.publish_at.as_deref(),
            Some("2027-01-01T00:00:00Z")
        );
        assert_eq!(
            item.thumbnail.as_deref(),
            Some("https://i.ytimg.com/vi/abcDEF12345/hqdefault.jpg")
        );
        assert!(item.published_text.is_some());
        assert_eq!(item.backend, StudioBackend::StudioWeb);
    }

    #[test]
    fn data_api_video_item_parses_full_resource() {
        let raw = json!({
            "id": "vidXYZ98765",
            "snippet": {
                "title": "Scheduled Launch",
                "description": "Release trailer",
                "publishedAt": "2026-06-01T12:00:00Z",
                "categoryId": "20",
                "tags": ["gaming", "launch"],
                "thumbnails": {
                    "default": { "url": "https://i.ytimg.com/vi/vidXYZ98765/default.jpg" },
                    "high": { "url": "https://i.ytimg.com/vi/vidXYZ98765/hqdefault.jpg" }
                }
            },
            "status": {
                "uploadStatus": "processed",
                "privacyStatus": "private",
                "publishAt": "2026-12-25T15:00:00Z",
                "selfDeclaredMadeForKids": false
            },
            "contentDetails": {
                "duration": "PT3M42S"
            },
            "statistics": {
                "viewCount": "12345",
                "likeCount": "678",
                "commentCount": "90"
            },
            "processingDetails": {
                "processingStatus": "succeeded"
            }
        });

        let item = parse_data_api_video_item(&raw).expect("data api video should parse");
        assert_eq!(item.video_id, "vidXYZ98765");
        assert_eq!(item.title, "Scheduled Launch");
        assert_eq!(item.description, "Release trailer");
        assert_eq!(item.privacy, StudioPrivacy::Private);
        assert!(!item.is_draft);
        assert_eq!(item.publish_at.as_deref(), Some("2026-12-25T15:00:00Z"));
        assert_eq!(
            item.published_text.as_deref(),
            Some("2026-06-01T12:00:00Z")
        );
        assert_eq!(item.duration_secs, Some(222));
        assert_eq!(item.duration_text.as_deref(), Some("3:42"));
        assert_eq!(item.views, 12_345);
        assert_eq!(item.likes, 678);
        assert_eq!(item.comments, 90);
        assert_eq!(item.status_label.as_deref(), Some("Scheduled"));
        assert_eq!(item.tags, vec!["gaming".to_string(), "launch".to_string()]);
        assert_eq!(item.category_id.as_deref(), Some("20"));
        assert_eq!(item.made_for_kids, Some(false));
        assert_eq!(item.allow_comments, None);
        assert_eq!(
            item.thumbnail.as_deref(),
            Some("https://i.ytimg.com/vi/vidXYZ98765/hqdefault.jpg")
        );
        assert_eq!(item.backend, StudioBackend::DataApiV3);
    }

    #[test]
    fn pkce_challenge_matches_rfc_7636_appendix_b_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(build_pkce_challenge(verifier), expected);
    }

    #[test]
    fn media_mime_guesses_video_and_thumbnail_extensions() {
        assert_eq!(guess_media_mime_from_ext("video.mp4"), "video/mp4");
        assert_eq!(
            guess_media_mime_from_ext(r"C:\Clips\Take 1.MOV"),
            "video/quicktime"
        );
        assert_eq!(guess_media_mime_from_ext("/tmp/demo.webm"), "video/webm");
        assert_eq!(
            guess_media_mime_from_ext("capture.mkv"),
            "video/x-matroska"
        );
        assert_eq!(guess_media_mime_from_ext("thumb.jpg"), "image/jpeg");
        assert_eq!(guess_media_mime_from_ext("THUMB.JPEG"), "image/jpeg");
        assert_eq!(guess_media_mime_from_ext("cover.png"), "image/png");
        assert_eq!(guess_media_mime_from_ext("banner.webp"), "image/webp");
        assert_eq!(
            guess_media_mime_from_ext("unknown.bin"),
            "application/octet-stream"
        );
        assert_eq!(
            guess_media_mime_from_ext("no_extension"),
            "application/octet-stream"
        );
    }
}
