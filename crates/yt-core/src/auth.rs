use crate::YtClient;
use crate::config::BROWSER_UA;
use crate::error::{Result, YtError};
use crate::innertube::{INNERTUBE_BASE, WEB_CLIENT_VERSION, collect_items, parse_tile};
use crate::json::{best_thumb, find, find_all, now_unix, opt_text, small_thumb, text};
use crate::types::{
    AccountInfo, ChannelAccount, ChannelItem, DeviceCode, DevicePollResult, HomeChip, HomeFeedPage,
    Item, NotificationItem, NotificationTarget, Page, PlaylistItem, PlaylistPrivacy,
    RemotePlaylistsSnapshot, VideoItem,
};
use base64::Engine;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub const TV_CLIENT_ID: &str =
    "861556708454-d6dlm3lh05idd8npek18k6be8ba3oc68.apps.googleusercontent.com";
pub const TV_CLIENT_SECRET: &str = "SboVhoG9s0rNafixCSGGKXAT";
pub const TV_SCOPE: &str =
    "http://gdata.youtube.com https://www.googleapis.com/auth/youtube-paid-content";
pub const TV_VERSION: &str = "7.20251120.13.00";
pub const TV_UA: &str = "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/25.lts.30.1034943-gold (unlike Gecko), Unknown_TV_Unknown_0/Unknown (Unknown, Unknown)";
pub const YOUTUBE_ORIGIN: &str = "https://www.youtube.com";
pub const GOOGLE_SIGNIN_URL: &str = "https://accounts.google.com/AccountChooser?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26app%3Ddesktop%26next%3Dhttps%253A%252F%252Fwww.youtube.com%252F";

const STS_CACHE_TTL_SECS: u64 = 24 * 3600;
const STS_CACHE_TTL: Duration = Duration::from_secs(STS_CACHE_TTL_SECS);
const TV_OAUTH_TOKEN_URL: &str = "https://www.youtube.com/o/oauth2/token";

fn is_tv_oauth_revocation_error(v: &Value) -> bool {
    v.get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|code| {
            code.eq_ignore_ascii_case("invalid_grant")
                || code.eq_ignore_ascii_case("unauthorized_client")
                || code.eq_ignore_ascii_case("deleted_client")
                || code.eq_ignore_ascii_case("invalid_client")
        })
}

fn json_auth_error_code(v: &Value) -> Option<u64> {
    let code = v.pointer("/error/code").and_then(Value::as_u64)?;
    matches!(code, 401 | 403).then_some(code)
}

fn response_indicates_logged_out(v: &Value) -> bool {
    let Some(services) = v
        .pointer("/responseContext/serviceTrackingParams")
        .and_then(Value::as_array)
    else {
        return false;
    };
    let mut saw_logged_out = false;
    for svc in services {
        let Some(params) = svc.get("params").and_then(Value::as_array) else {
            continue;
        };
        for p in params {
            if p.get("key").and_then(Value::as_str) == Some("logged_in") {
                match p.get("value").and_then(Value::as_str).map(str::trim) {
                    Some("1") => return false,
                    Some("0") => saw_logged_out = true,
                    _ => {}
                }
            }
        }
    }
    saw_logged_out
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TvOAuthTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WebCookieSession {
    pub cookies: BTreeMap<String, String>,
    pub user_session_id: Option<String>,
    pub channel_syncid: Option<String>,
    pub session_index: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AuthSession {
    pub tv: Option<TvOAuthTokens>,
    pub web: Option<WebCookieSession>,
    pub account: Option<AccountInfo>,
    pub channels: Vec<ChannelAccount>,
    pub active_page_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WatchtimeSession {
    pub video_id: String,
    pub playback_url: String,
    pub watchtime_url: String,
    pub cpn: String,
    pub len: f64,
    pub started_unix: i64,
    pub last_ping_unix: i64,
    pub last_cmt: f64,
    pub pings: u32,
    pub playing: bool,
}

fn youtube_cookie_domain_score(raw_domain: &str) -> u8 {
    if raw_domain == ".youtube.com" {
        3
    } else if raw_domain == "youtube.com" {
        2
    } else if raw_domain == "www.youtube.com" || raw_domain == ".www.youtube.com" {
        1
    } else {
        0
    }
}

pub fn parse_cookies_txt(text: &str) -> BTreeMap<String, String> {
    let now = now_unix();
    let mut ranked: BTreeMap<String, (u8, String)> = BTreeMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 7 {
            continue;
        }
        let raw_domain = fields[0].trim().to_ascii_lowercase();
        let domain = raw_domain.trim_start_matches('.');
        if domain != "youtube.com" && !domain.ends_with(".youtube.com") {
            continue;
        }
        if let Ok(exp) = fields[4].trim().parse::<i64>()
            && exp > 0
            && exp <= now
        {
            continue;
        }
        let score = youtube_cookie_domain_score(&raw_domain);
        let name = fields[5].trim();
        if !name.is_empty() {
            let replace = ranked
                .get(name)
                .is_none_or(|(prev_score, _)| score >= *prev_score);
            if replace {
                ranked.insert(
                    name.to_string(),
                    (score, fields[6].trim_end_matches('\r').to_string()),
                );
            }
        }
    }
    ranked.into_iter().map(|(k, (_, v))| (k, v)).collect()
}

pub fn parse_cookie_header(raw: &str) -> BTreeMap<String, String> {
    let trimmed = raw.trim();
    let stripped = if let Some(prefix) = trimmed.get(..7)
        && prefix.eq_ignore_ascii_case("cookie:")
    {
        &trimmed[7..]
    } else {
        trimmed
    };
    let mut out = BTreeMap::new();
    for part in stripped.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((k, v)) = part.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            if !k.is_empty() {
                out.insert(k.to_string(), v.to_string());
            }
        }
    }
    out
}

pub fn has_valid_web_cookies(cookies: &BTreeMap<String, String>) -> bool {
    let has_apisid = cookies
        .get("SAPISID")
        .is_some_and(|v| !v.is_empty())
        || cookies
            .get("__Secure-3PAPISID")
            .is_some_and(|v| !v.is_empty());
    let has_sid = cookies.get("SID").is_some_and(|v| !v.is_empty())
        || cookies
            .get("__Secure-3PSID")
            .is_some_and(|v| !v.is_empty());
    has_apisid && has_sid
}

pub fn parse_datasync_id(raw: &str) -> (Option<String>, Option<String>) {
    let (first, second) = raw.split_once("||").unwrap_or((raw, ""));
    let first = first.trim();
    let second = second.trim();
    if !second.is_empty() {
        (
            (!first.is_empty()).then(|| first.to_string()),
            Some(second.to_string()),
        )
    } else {
        (None, (!first.is_empty()).then(|| first.to_string()))
    }
}

pub fn extract_bootstrap_meta(html: &str) -> (Option<String>, Option<String>, u32) {
    let mut channel_syncid = None;
    let mut user_session_id = None;
    let mut session_index = None;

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
                    if let Some(ds) = val.get("DATASYNC_ID").and_then(Value::as_str) {
                        let (ch, uid) = parse_datasync_id(ds);
                        if ch.is_some() {
                            channel_syncid = ch;
                        }
                        if uid.is_some() {
                            user_session_id = uid;
                        }
                    }
                    if let Some(si) = val.get("SESSION_INDEX").and_then(|v| {
                        v.as_u64()
                            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    }) {
                        session_index = Some(si as u32);
                    }
                }
            }
        }
        search_from = after_call;
    }

    if user_session_id.is_none()
        && let Some(ds) = extract_json_str_prop(html, "DATASYNC_ID")
    {
        let (ch, uid) = parse_datasync_id(&ds);
        channel_syncid = ch;
        user_session_id = uid;
    }
    if session_index.is_none() {
        session_index = extract_json_u32_prop(html, "SESSION_INDEX");
    }

    (channel_syncid, user_session_id, session_index.unwrap_or(0))
}

pub(crate) fn find_matching_brace(s: &str, start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (rel, ch) in s[start..].char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(start + rel);
                }
            }
            _ => {}
        }
    }
    None
}

pub(crate) fn extract_json_str_prop(html: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut from = 0;
    while let Some(rel) = html[from..].find(&needle) {
        let after_key = html[from + rel + needle.len()..].trim_start();
        if let Some(after_colon) = after_key.strip_prefix(':') {
            let val = after_colon.trim_start();
            if let Some(inner) = val.strip_prefix('"') {
                let mut escaped = false;
                for (i, ch) in inner.char_indices() {
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        let raw_json_str = &val[..i + 2];
                        if let Ok(decoded) = serde_json::from_str::<String>(raw_json_str) {
                            return Some(decoded);
                        }
                        break;
                    }
                }
            }
        }
        from = from + rel + needle.len();
    }
    None
}

fn extract_json_u32_prop(html: &str, key: &str) -> Option<u32> {
    let needle = format!("\"{key}\"");
    let mut from = 0;
    while let Some(rel) = html[from..].find(&needle) {
        let after_key = html[from + rel + needle.len()..].trim_start();
        if let Some(after_colon) = after_key.strip_prefix(':') {
            let val = after_colon.trim_start();
            if let Some(rest) = val.strip_prefix('"') {
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(n) = digits.parse::<u32>() {
                    return Some(n);
                }
            } else {
                let digits: String = val.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(n) = digits.parse::<u32>() {
                    return Some(n);
                }
            }
        }
        from = from + rel + needle.len();
    }
    None
}

fn sha1_hex(input: &str) -> String {
    Sha1::digest(input.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn build_sapisidhash_header(
    cookies: &BTreeMap<String, String>,
    origin: &str,
    ts: i64,
    user_session_id: Option<&str>,
) -> Option<String> {
    let uid = user_session_id.map(str::trim).filter(|u| !u.is_empty());
    let primary = cookies
        .get("SAPISID")
        .filter(|v| !v.is_empty())
        .or_else(|| cookies.get("__Secure-3PAPISID").filter(|v| !v.is_empty()));
    let sid_1p = cookies.get("__Secure-1PAPISID").filter(|v| !v.is_empty());
    let sid_3p = cookies.get("__Secure-3PAPISID").filter(|v| !v.is_empty());

    let parts: Vec<String> = [
        ("SAPISIDHASH", primary),
        ("SAPISID1PHASH", sid_1p),
        ("SAPISID3PHASH", sid_3p),
    ]
    .into_iter()
    .filter_map(|(scheme, maybe_sid)| {
        let sid = maybe_sid?;
        Some(if let Some(u) = uid {
            let hex = sha1_hex(&format!("{u} {ts} {sid} {origin}"));
            format!("{scheme} {ts}_{hex}_u")
        } else {
            let hex = sha1_hex(&format!("{ts} {sid} {origin}"));
            format!("{scheme} {ts}_{hex}")
        })
    })
    .collect();

    (!parts.is_empty()).then(|| parts.join(" "))
}

fn push_varint(out: &mut Vec<u8>, mut v: u64) {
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

fn push_len_field(out: &mut Vec<u8>, field_num: u64, bytes: &[u8]) {
    push_varint(out, (field_num << 3) | 2);
    push_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

pub fn encode_create_comment_params(video_id: &str) -> String {
    let mut buf = Vec::new();
    if !video_id.is_empty() {
        push_len_field(&mut buf, 2, video_id.as_bytes());
    }
    push_len_field(&mut buf, 5, &[]);
    push_varint(&mut buf, 10 << 3);
    push_varint(&mut buf, 7);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&buf);
    url::form_urlencoded::byte_serialize(b64.as_bytes()).collect()
}

pub fn encode_live_chat_params(channel_id: &str, video_id: &str) -> String {
    let mut ids = Vec::new();
    push_len_field(&mut ids, 1, channel_id.as_bytes());
    push_len_field(&mut ids, 2, video_id.as_bytes());

    let mut inner = Vec::new();
    push_len_field(&mut inner, 5, &ids);

    let mut buf = Vec::new();
    push_len_field(&mut buf, 1, &inner);
    buf.extend_from_slice(&[0x10, 0x01, 0x18, 0x04]);

    let engine = base64::engine::general_purpose::STANDARD;
    let first = engine.encode(&buf);
    let uri: String = url::form_urlencoded::byte_serialize(first.as_bytes()).collect();
    engine.encode(uri.as_bytes())
}

pub fn is_youtube_https(raw: &str) -> bool {
    let Some(rest) = raw.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty()
        && !host.starts_with('.')
        && !host.contains(['@', ':'])
        && (host == "youtube.com" || host.ends_with(".youtube.com"))
}

impl YtClient {
    pub fn load_auth_session(&self, session: AuthSession) {
        self.bump_auth_generation();
        *self.inner.auth.write() = session;
        self.clear_stream_cache();
        self.inner.history_removal_tokens.lock().clear();
        *self.inner.studio_bootstrap.write() = None;
        self.set_session_expired_notice(false);
    }

    pub fn auth_session(&self) -> AuthSession {
        self.inner.auth.read().clone()
    }

    pub(crate) fn web_cookie_header(&self) -> Option<String> {
        let auth = self.inner.auth.read();
        let web = auth
            .web
            .as_ref()
            .filter(|w| has_valid_web_cookies(&w.cookies))?;
        Some(format_cookie_header(&web.cookies))
    }

    pub fn has_web_auth(&self) -> bool {
        self.inner
            .auth
            .read()
            .web
            .as_ref()
            .is_some_and(|w| has_valid_web_cookies(&w.cookies))
    }

    pub fn has_tv_auth(&self) -> bool {
        let now = now_unix();
        self.inner.auth.read().tv.as_ref().is_some_and(|t| {
            !t.refresh_token.is_empty() || (!t.access_token.is_empty() && t.expires_at > now)
        })
    }

    pub fn is_signed_in(&self) -> bool {
        self.has_web_auth() || self.has_tv_auth()
    }

    pub fn account_info(&self) -> Option<AccountInfo> {
        self.inner.auth.read().account.clone()
    }

    pub fn channels(&self) -> Vec<ChannelAccount> {
        self.inner.auth.read().channels.clone()
    }

    pub async fn start_tv_device_auth(&self) -> Result<DeviceCode> {
        let device_id: String = {
            let mut r = rand::rng();
            (0..32)
                .map(|_| format!("{:x}", r.random_range(0..16u8)))
                .collect()
        };
        let url = "https://www.youtube.com/o/oauth2/device/code";
        let resp = self
            .http_client()
            .post(url)
            .header("User-Agent", TV_UA)
            .json(&json!({
                "client_id": TV_CLIENT_ID,
                "scope": TV_SCOPE,
                "device_id": device_id,
                "device_model": "ytlr::",
            }))
            .send()
            .await?;
        let status = resp.status().as_u16();
        let raw = resp.text().await?;
        let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        if let Some(err) = v.get("error").and_then(Value::as_str) {
            return Err(YtError::AuthFailed(format!("device code error: {err}")));
        }
        if status >= 400 {
            return Err(YtError::HttpStatus {
                status,
                url: url.into(),
                body: raw.chars().take(300).collect(),
            });
        }
        Ok(DeviceCode {
            device_code: v
                .get("device_code")
                .and_then(Value::as_str)
                .ok_or_else(|| YtError::UnexpectedResponse("missing device_code".into()))?
                .to_string(),
            user_code: v
                .get("user_code")
                .and_then(Value::as_str)
                .ok_or_else(|| YtError::UnexpectedResponse("missing user_code".into()))?
                .to_string(),
            verification_url: v
                .get("verification_url")
                .and_then(Value::as_str)
                .unwrap_or("https://www.google.com/device")
                .to_string(),
            interval: v.get("interval").and_then(Value::as_u64).unwrap_or(5),
            expires_in: v.get("expires_in").and_then(Value::as_u64).unwrap_or(1800),
        })
    }

    fn apply_tv_tokens_preserving_web_account(
        &self,
        tokens: TvOAuthTokens,
    ) -> (Option<TvOAuthTokens>, Option<AccountInfo>) {
        let mut auth = self.inner.auth.write();
        let prev_tv = auth.tv.clone();
        auth.tv = Some(tokens);
        let preserved_web = if auth.web.is_some() {
            auth.account.clone()
        } else {
            None
        };
        (prev_tv, preserved_web)
    }

    pub async fn poll_tv_device_auth(&self, dc: &DeviceCode) -> Result<DevicePollResult> {
        self.poll_tv_device_auth_with_cancel(dc, None).await
    }

    pub async fn poll_tv_device_auth_with_cancel(
        &self,
        dc: &DeviceCode,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<DevicePollResult> {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(YtError::AuthFailed("cancelled".into()));
        }
        let url = "https://www.youtube.com/o/oauth2/token";
        let resp = self
            .http_client()
            .post(url)
            .header("User-Agent", TV_UA)
            .json(&json!({
                "client_id": TV_CLIENT_ID,
                "client_secret": TV_CLIENT_SECRET,
                "code": dc.device_code,
                "grant_type": "http://oauth.net/grant_type/device/1.0",
            }))
            .send()
            .await?;
        let status = resp.status().as_u16();
        let raw = resp.text().await?;
        let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);

        if let Some(err) = v.get("error").and_then(Value::as_str) {
            return match err {
                "authorization_pending" => Ok(DevicePollResult::Pending),
                "slow_down" => Ok(DevicePollResult::SlowDown),
                "expired_token" => Err(YtError::AuthFailed(
                    "The code expired. Try again.".into(),
                )),
                "access_denied" => Err(YtError::AuthFailed("Sign-in was cancelled.".into())),
                other => Err(YtError::AuthFailed(format!("Sign-in failed: {other}"))),
            };
        }
        if status >= 400 {
            return Err(YtError::HttpStatus {
                status,
                url: url.into(),
                body: raw.chars().take(300).collect(),
            });
        }
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(YtError::AuthFailed("cancelled".into()));
        }

        let access_token = v
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| YtError::AuthFailed("missing access_token".into()))?
            .to_string();
        let refresh_token = v
            .get("refresh_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let expires_in = v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);

        let (prev_tv, preserved_web_account) = self.apply_tv_tokens_preserving_web_account(
            TvOAuthTokens {
                access_token,
                refresh_token,
                expires_at: now_unix() + expires_in - 60,
            },
        );

        let account = if let Some(acc) = preserved_web_account {
            acc
        } else {
            let fetched = self
                .fetch_tv_account_info()
                .await
                .unwrap_or_else(|_| AccountInfo {
                    name: "YouTube account".into(),
                    ..Default::default()
                });
            if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                self.inner.auth.write().tv = prev_tv;
                return Err(YtError::AuthFailed("cancelled".into()));
            }
            let mut auth = self.inner.auth.write();
            if auth.web.is_some()
                && let Some(web_acc) = auth.account.clone()
            {
                web_acc
            } else {
                auth.account = Some(fetched.clone());
                fetched
            }
        };
        self.clear_stream_cache();
        self.set_auth_dirty(true);
        Ok(DevicePollResult::Done(account))
    }

    pub async fn refresh_tv_token(&self) -> Result<String> {
        {
            let cur = self
                .inner
                .auth
                .read()
                .tv
                .clone()
                .ok_or_else(|| YtError::AuthRequired("TV sign-in required".into()))?;
            if cur.expires_at > now_unix() && !cur.access_token.is_empty() {
                return Ok(cur.access_token);
            }
        }

        let _guard = self.inner.tv_refresh_lock.lock().await;
        let (auth_gen, cur) = {
            let auth = self.inner.auth.read();
            let auth_gen = self.auth_generation();
            let cur = auth
                .tv
                .clone()
                .ok_or_else(|| YtError::AuthRequired("TV sign-in required".into()))?;
            (auth_gen, cur)
        };
        if cur.expires_at > now_unix() && !cur.access_token.is_empty() {
            return Ok(cur.access_token);
        }
        if cur.refresh_token.is_empty() {
            return Err(YtError::AuthFailed("missing TV refresh token".into()));
        }
        self.perform_tv_token_refresh(auth_gen, &cur.refresh_token, TV_OAUTH_TOKEN_URL)
            .await
    }

    pub async fn refresh_tv_token_if_expiring(&self, margin_secs: i64) -> Result<bool> {
        self.refresh_tv_token_if_expiring_at(margin_secs, TV_OAUTH_TOKEN_URL)
            .await
    }

    async fn refresh_tv_token_if_expiring_at(
        &self,
        margin_secs: i64,
        token_url: &str,
    ) -> Result<bool> {
        {
            let auth = self.inner.auth.read();
            let Some(cur) = auth.tv.as_ref() else {
                return Ok(false);
            };
            if cur.refresh_token.is_empty() {
                return Ok(false);
            }
            if !cur.access_token.is_empty()
                && cur.expires_at.saturating_sub(now_unix()) > margin_secs
            {
                return Ok(false);
            }
        }

        let _guard = self.inner.tv_refresh_lock.lock().await;
        let (auth_gen, cur) = {
            let auth = self.inner.auth.read();
            let auth_gen = self.auth_generation();
            let Some(cur) = auth.tv.clone() else {
                return Ok(false);
            };
            (auth_gen, cur)
        };
        if cur.refresh_token.is_empty() {
            return Ok(false);
        }
        if !cur.access_token.is_empty()
            && cur.expires_at.saturating_sub(now_unix()) > margin_secs
        {
            return Ok(false);
        }
        self.perform_tv_token_refresh(auth_gen, &cur.refresh_token, token_url)
            .await?;
        Ok(true)
    }

    async fn perform_tv_token_refresh(
        &self,
        auth_gen: u64,
        refresh_token: &str,
        url: &str,
    ) -> Result<String> {
        let resp = self
            .http_client()
            .post(url)
            .header("User-Agent", TV_UA)
            .json(&json!({
                "client_id": TV_CLIENT_ID,
                "client_secret": TV_CLIENT_SECRET,
                "refresh_token": refresh_token,
                "grant_type": "refresh_token",
            }))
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
                .map(str::trim)
                .filter(|s| !s.is_empty());
            {
                let mut auth = self.inner.auth.write();
                if self.auth_generation() == auth_gen {
                    if let Some(tv) = auth.tv.as_mut() {
                        tv.access_token = tok.to_string();
                        tv.expires_at = now_unix() + exp - 60;
                        if let Some(next_rt) = rotated_refresh {
                            tv.refresh_token = next_rt.to_string();
                        }
                    }
                    self.set_auth_dirty(true);
                }
            }
            return Ok(tok.to_string());
        }
        if (status == 400 || status == 401) && is_tv_oauth_revocation_error(&v) {
            let cleared_all = {
                let mut auth = self.inner.auth.write();
                if self.auth_generation() != auth_gen {
                    return Err(YtError::AuthFailed(
                        "TV authorization was revoked or expired".into(),
                    ));
                }
                auth.tv = None;
                let cleared_all = if auth.web.is_none() {
                    auth.account = None;
                    auth.channels.clear();
                    auth.active_page_id = None;
                    true
                } else {
                    false
                };
                self.set_auth_dirty(true);
                cleared_all
            };
            if cleared_all && self.auth_generation() == auth_gen {
                self.inner.history_removal_tokens.lock().clear();
                self.clear_stream_cache();
            }
            return Err(YtError::AuthFailed(
                "TV authorization was revoked or expired".into(),
            ));
        }
        Err(YtError::HttpStatus {
            status,
            url: url.into(),
            body: raw.chars().take(300).collect(),
        })
    }

    pub async fn call_tv(&self, endpoint: &str, mut body: Value) -> Result<Value> {
        let cfg = self.config();
        let mut client = json!({
            "clientName": "TVHTML5",
            "clientVersion": TV_VERSION,
            "hl": cfg.language,
        });
        if let Some(gl) = crate::config::effective_gl(&cfg.region) {
            client["gl"] = json!(gl);
        }
        body["context"] = json!({ "client": client });
        let clean_ep = endpoint.trim_start_matches('/');
        let url = format!("{INNERTUBE_BASE}/{clean_ep}?prettyPrint=false");

        let auth_gen = self.auth_generation();
        let can_retry_transient = crate::innertube::is_idempotent_innertube_endpoint(clean_ep);
        let mut refreshed_token = false;
        let mut retried_transient = false;
        loop {
            if self.auth_generation() != auth_gen {
                return Err(YtError::AuthFailed(
                    "YouTube TV session changed during request".into(),
                ));
            }
            let token = self.refresh_tv_token().await?;
            let resp = match self
                .http_client()
                .post(&url)
                .header("User-Agent", TV_UA)
                .header("Authorization", format!("Bearer {token}"))
                .header("X-YouTube-Client-Name", "7")
                .header("X-YouTube-Client-Version", TV_VERSION)
                .header("Origin", YOUTUBE_ORIGIN)
                .json(&body)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) if can_retry_transient && !retried_transient && !e.is_builder() => {
                    retried_transient = true;
                    tokio::time::sleep(crate::innertube::INNERTUBE_RETRY_BACKOFF).await;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let status = resp.status().as_u16();
            let text_body = match resp.text().await {
                Ok(t) => t,
                Err(_) if can_retry_transient && !retried_transient => {
                    retried_transient = true;
                    tokio::time::sleep(crate::innertube::INNERTUBE_RETRY_BACKOFF).await;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            if status == 401 && !refreshed_token {
                refreshed_token = true;
                let mut auth = self.inner.auth.write();
                if self.auth_generation() != auth_gen {
                    return Err(YtError::AuthFailed(
                        "YouTube TV session changed during request".into(),
                    ));
                }
                if let Some(tv) = auth.tv.as_mut() {
                    tv.access_token.clear();
                    tv.expires_at = 0;
                }
                continue;
            }
            if status == 401 || status == 403 {
                return Err(YtError::AuthFailed(format!(
                    "YouTube TV refused credentials (HTTP {status})"
                )));
            }
            if status >= 400 {
                if can_retry_transient
                    && !retried_transient
                    && crate::innertube::is_retryable_innertube_status(status)
                {
                    retried_transient = true;
                    tokio::time::sleep(crate::innertube::INNERTUBE_RETRY_BACKOFF).await;
                    continue;
                }
                return Err(YtError::HttpStatus {
                    status,
                    url,
                    body: text_body.chars().take(300).collect(),
                });
            }
            return Ok(serde_json::from_str(&text_body)?);
        }
    }

    async fn fetch_tv_account_info(&self) -> Result<AccountInfo> {
        let r = self
            .call_tv(
                "account/accounts_list",
                json!({ "accountReadMask": { "returnOwner": true } }),
            )
            .await?;
        let item = find(&r, "accountItem")
            .or_else(|| find(&r, "accountItemRenderer"))
            .unwrap_or(&r);
        let name = item
            .get("accountName")
            .map(text)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "YouTube account".into());
        let handle = item
            .get("channelHandle")
            .map(text)
            .filter(|s| !s.is_empty());
        let avatar = item.get("accountPhoto").and_then(best_thumb);
        Ok(AccountInfo {
            name,
            handle,
            email: None,
            avatar,
        })
    }

    pub async fn connect_web_cookies(
        &self,
        cookies: BTreeMap<String, String>,
    ) -> Result<AccountInfo> {
        self.connect_web_cookies_with_cancel(cookies, None).await
    }

    pub async fn connect_web_cookies_with_cancel(
        &self,
        cookies: BTreeMap<String, String>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<AccountInfo> {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(YtError::AuthFailed("cancelled".into()));
        }
        if !has_valid_web_cookies(&cookies) {
            return Err(YtError::AuthFailed(
                "These cookies are not from a signed-in YouTube session.".into(),
            ));
        }

        let cookie_hdr = format_cookie_header(&cookies);
        let (channel_syncid, user_session_id, session_index) = self
            .fetch_bootstrap_meta(&cookie_hdr)
            .await
            .unwrap_or((None, None, 0));

        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(YtError::AuthFailed("cancelled".into()));
        }

        let prev = self.auth_session();
        let prev_expired_notice = self.inner.session_expired_notice.load(Ordering::Acquire);
        {
            let mut auth = self.inner.auth.write();
            auth.active_page_id = channel_syncid.clone();
            auth.web = Some(WebCookieSession {
                cookies,
                user_session_id,
                channel_syncid,
                session_index,
            });
        }

        let account = match self.fetch_web_account_info().await {
            Ok(acc) => acc,
            Err(e) => {
                *self.inner.auth.write() = prev;
                self.set_session_expired_notice(prev_expired_notice);
                return Err(e);
            }
        };

        let channels = self
            .fetch_web_channel_switcher(session_index)
            .await
            .unwrap_or_default();

        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            *self.inner.auth.write() = prev;
            self.set_session_expired_notice(prev_expired_notice);
            return Err(YtError::AuthFailed("cancelled".into()));
        }

        {
            let mut auth = self.inner.auth.write();
            auth.account = Some(account.clone());
            auth.channels = channels;
        }
        self.clear_stream_cache();
        self.inner.history_removal_tokens.lock().clear();
        *self.inner.studio_bootstrap.write() = None;
        self.set_session_expired_notice(false);
        self.set_auth_dirty(true);
        Ok(account)
    }

    pub async fn connect_web_cookies_txt(&self, text: &str) -> Result<AccountInfo> {
        self.connect_web_cookies_txt_with_cancel(text, None).await
    }

    pub async fn connect_web_cookies_txt_with_cancel(
        &self,
        text: &str,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<AccountInfo> {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(YtError::AuthFailed("cancelled".into()));
        }
        let cookies = parse_cookies_txt(text);
        if cookies.is_empty() {
            return Err(YtError::AuthFailed(
                "No youtube.com cookies found in cookies.txt text.".into(),
            ));
        }
        self.connect_web_cookies_with_cancel(cookies, cancel).await
    }

    pub async fn connect_web_cookie_header(&self, raw: &str) -> Result<AccountInfo> {
        self.connect_web_cookie_header_with_cancel(raw, None).await
    }

    pub async fn connect_web_cookie_header_with_cancel(
        &self,
        raw: &str,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<AccountInfo> {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(YtError::AuthFailed("cancelled".into()));
        }
        let cookies = if raw.contains('\t') {
            parse_cookies_txt(raw)
        } else {
            parse_cookie_header(raw)
        };
        if cookies.is_empty() {
            return Err(YtError::AuthFailed(
                "No valid cookies found in input.".into(),
            ));
        }
        self.connect_web_cookies_with_cancel(cookies, cancel).await
    }

    async fn fetch_bootstrap_meta(
        &self,
        cookie_hdr: &str,
    ) -> Option<(Option<String>, Option<String>, u32)> {
        self.fetch_bootstrap_meta_for_authuser(cookie_hdr, None)
            .await
    }

    async fn fetch_bootstrap_meta_for_authuser(
        &self,
        cookie_hdr: &str,
        session_index: Option<u32>,
    ) -> Option<(Option<String>, Option<String>, u32)> {
        let url = match session_index {
            Some(idx) if idx > 0 => {
                format!("https://www.youtube.com/results?search_query=&authuser={idx}")
            }
            _ => "https://www.youtube.com/results?search_query=".to_string(),
        };
        let resp = self
            .http_client()
            .get(&url)
            .header("User-Agent", BROWSER_UA)
            .header("Cookie", cookie_hdr)
            .header("Accept", "text/html,*/*")
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let html = resp.text().await.ok()?;
        Some(extract_bootstrap_meta(&html))
    }

    async fn fetch_web_account_info(&self) -> Result<AccountInfo> {
        self.fetch_web_account_info_at(INNERTUBE_BASE).await
    }

    async fn fetch_web_account_info_at(&self, api_base: &str) -> Result<AccountInfo> {
        let r = self
            .call_web_authed_with_client_at(
                api_base,
                "account/account_menu",
                json!({}),
                "WEB",
                "1",
                WEB_CLIENT_VERSION,
                crate::config::BROWSER_UA,
            )
            .await?;
        let header = find(&r, "activeAccountHeaderRenderer")
            .or_else(|| find(&r, "accountItemRenderer"))
            .or_else(|| find(&r, "accountItem"))
            .ok_or_else(|| YtError::AuthFailed("session is not signed in".into()))?;
        let name = header
            .get("accountName")
            .map(text)
            .filter(|s| !s.is_empty());
        let handle = header
            .get("channelHandle")
            .map(text)
            .filter(|s| !s.is_empty());
        let email = header
            .get("email")
            .map(text)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                find(&r, "googleAccountHeaderRenderer")
                    .and_then(|g| g.get("email"))
                    .map(text)
                    .filter(|s| !s.is_empty())
            });
        let avatar = header.get("accountPhoto").and_then(best_thumb);
        let name = name
            .or_else(|| handle.clone())
            .ok_or_else(|| YtError::AuthFailed("session is not signed in".into()))?;
        Ok(AccountInfo {
            name,
            handle,
            email,
            avatar,
        })
    }

    async fn fetch_web_channel_switcher(
        &self,
        default_session_index: u32,
    ) -> Result<Vec<ChannelAccount>> {
        let r = self
            .call_web_authed(
                "account/accounts_list",
                json!({
                    "requestType": "ACCOUNTS_LIST_REQUEST_TYPE_CHANNEL_SWITCHER",
                    "callCircumstance": "SWITCHING_USERS_FULL",
                }),
            )
            .await?;
        Ok(parse_channel_switcher(&r, default_session_index))
    }

    pub async fn switch_channel(
        &self,
        page_id: Option<String>,
        session_index: u32,
    ) -> Result<AccountInfo> {
        self.switch_channel_at(page_id, session_index, INNERTUBE_BASE)
            .await
    }

    async fn switch_channel_at(
        &self,
        page_id: Option<String>,
        session_index: u32,
        api_base: &str,
    ) -> Result<AccountInfo> {
        if !self.has_web_auth() {
            return Err(YtError::AuthRequired(
                "web sign-in required to switch channels".into(),
            ));
        }
        let page_id = page_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let prev = self.auth_session();
        let prev_expired_notice = self.inner.session_expired_notice.load(Ordering::Acquire);
        let session_index_changed = prev
            .web
            .as_ref()
            .is_some_and(|w| w.session_index != session_index);
        let cookie_hdr = {
            let mut auth = self.inner.auth.write();
            auth.active_page_id = page_id.clone();
            if let Some(web) = auth.web.as_mut() {
                web.session_index = session_index;
                web.channel_syncid = page_id.clone();
                format_cookie_header(&web.cookies)
            } else {
                String::new()
            }
        };
        if session_index_changed
            && !cookie_hdr.is_empty()
            && let Some((ch_sync, user_sess, _)) = self
                .fetch_bootstrap_meta_for_authuser(&cookie_hdr, Some(session_index))
                .await
        {
            let mut auth = self.inner.auth.write();
            let active_page_is_none = auth.active_page_id.is_none();
            if let Some(web) = auth.web.as_mut() {
                if user_sess.is_some() {
                    web.user_session_id = user_sess;
                }
                if page_id.is_none() {
                    web.channel_syncid = None;
                } else if ch_sync.is_some() && active_page_is_none {
                    web.channel_syncid = ch_sync;
                }
            }
        }
        let acc = match self.fetch_web_account_info_at(api_base).await {
            Ok(a) => a,
            Err(e) => {
                *self.inner.auth.write() = prev;
                self.inner
                    .session_expired_notice
                    .store(prev_expired_notice, Ordering::Release);
                return Err(e);
            }
        };
        {
            let mut auth = self.inner.auth.write();
            auth.account = Some(acc.clone());
            for ch in &mut auth.channels {
                ch.selected = ch.page_id == page_id && ch.session_index == session_index;
            }
        }
        self.bump_auth_generation();
        self.inner.history_removal_tokens.lock().clear();
        self.inner.studio_bootstrap.write().take();
        self.clear_stream_cache();
        self.clear_page_cache();
        self.set_auth_dirty(true);
        Ok(acc)
    }

    fn clear_stale_web_session_if_gen(&self, expected_gen: Option<u64>) -> Option<u64> {
        let new_gen = {
            let mut auth = self.inner.auth.write();
            if let Some(auth_gen) = expected_gen
                && (self.auth_generation() != auth_gen || auth.web.is_none())
            {
                return None;
            }
            let next_gen = self.bump_auth_generation();
            auth.web = None;
            auth.active_page_id = None;
            auth.channels.clear();
            if auth.tv.is_none() {
                auth.account = None;
            }
            self.set_auth_dirty(true);
            next_gen
        };
        if self.auth_generation() == new_gen {
            self.inner.history_removal_tokens.lock().clear();
            self.inner.studio_bootstrap.write().take();
            self.clear_stream_cache();
            self.clear_page_cache();
        }
        Some(new_gen)
    }

    fn clear_stale_web_session(&self) -> Option<u64> {
        self.clear_stale_web_session_if_gen(None)
    }

    async fn expire_web_session_if_gen(&self, auth_gen: u64) -> bool {
        if let Some(new_gen) = self.clear_stale_web_session_if_gen(Some(auth_gen)) {
            self.set_session_expired_notice(true);
            self.refresh_account_from_tv_if_present(Some(new_gen)).await;
            return true;
        }
        false
    }

    async fn refresh_account_from_tv_if_present(&self, expected_gen: Option<u64>) {
        let auth_gen = {
            let auth = self.inner.auth.read();
            let auth_gen = expected_gen.unwrap_or_else(|| self.auth_generation());
            if expected_gen.is_some_and(|g| self.auth_generation() != g) || auth.tv.is_none() {
                return;
            }
            auth_gen
        };
        let next_acc = self.fetch_tv_account_info().await.ok();
        let mut auth = self.inner.auth.write();
        if self.auth_generation() != auth_gen {
            return;
        }
        if auth.web.is_none() {
            auth.account = if auth.tv.is_some() { next_acc } else { None };
            self.set_auth_dirty(true);
        }
    }

    async fn revoke_tv_token(&self, tokens: &TvOAuthTokens) {
        let tok = if !tokens.refresh_token.is_empty() {
            tokens.refresh_token.as_str()
        } else {
            tokens.access_token.as_str()
        };
        if !tok.is_empty()
            && let Ok(mut u) = url::Url::parse("https://www.youtube.com/o/oauth2/revoke")
        {
            u.query_pairs_mut().append_pair("token", tok);
            let _ = self.http_client().post(u).send().await;
        }
    }

    pub async fn revoke_session_tokens(
        &self,
        session: &AuthSession,
        studio_oauth: Option<&crate::studio::StudioOAuthTokens>,
    ) {
        if let Some(tv) = session.tv.as_ref() {
            self.revoke_tv_token(tv).await;
        }
        if let Some(tok) = studio_oauth {
            self.revoke_studio_oauth_token(tok).await;
        }
    }

    pub async fn verify_web_session(&self) -> Result<bool> {
        self.verify_web_session_at(INNERTUBE_BASE).await
    }

    async fn verify_web_session_at(&self, api_base: &str) -> Result<bool> {
        let auth_gen = {
            let auth = self.inner.auth.read();
            let auth_gen = self.auth_generation();
            if !auth
                .web
                .as_ref()
                .is_some_and(|w| has_valid_web_cookies(&w.cookies))
            {
                return Ok(false);
            }
            auth_gen
        };
        match self.fetch_web_account_info_at(api_base).await {
            Ok(acc) => {
                {
                    let mut auth = self.inner.auth.write();
                    if self.auth_generation() == auth_gen {
                        auth.account = Some(acc);
                        self.set_auth_dirty(true);
                    }
                }
                Ok(true)
            }
            Err(YtError::AuthFailed(_) | YtError::AuthRequired(_)) => {
                self.expire_web_session_if_gen(auth_gen).await;
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    pub async fn disconnect_web(&self) -> Result<()> {
        self.inner.studio_bootstrap.write().take();
        self.set_session_expired_notice(false);
        let new_gen = self.clear_stale_web_session();
        self.refresh_account_from_tv_if_present(new_gen).await;
        Ok(())
    }

    pub async fn disconnect_tv(&self) -> Result<()> {
        let tv = {
            let mut auth = self.inner.auth.write();
            let tv = auth.tv.take();
            if auth.web.is_none() {
                auth.account = None;
            }
            tv
        };
        self.clear_stream_cache();
        self.set_auth_dirty(true);
        if let Some(tokens) = tv {
            self.revoke_tv_token(&tokens).await;
        }
        Ok(())
    }

    pub async fn sign_out(&self) -> Result<()> {
        let tv = {
            let mut auth = self.inner.auth.write();
            let tv = auth.tv.take();
            *auth = AuthSession::default();
            tv
        };
        self.inner.history_removal_tokens.lock().clear();
        self.inner.studio_bootstrap.write().take();
        self.clear_stream_cache();
        self.set_session_expired_notice(false);
        self.set_auth_dirty(true);

        if let Some(tokens) = tv {
            self.revoke_tv_token(&tokens).await;
        }
        Ok(())
    }

    pub(crate) async fn call_web_authed_with_client(
        &self,
        endpoint: &str,
        body: Value,
        client_name: &str,
        client_id: &str,
        client_version: &str,
        user_agent: &str,
    ) -> Result<Value> {
        self.call_web_authed_with_client_at(
            INNERTUBE_BASE,
            endpoint,
            body,
            client_name,
            client_id,
            client_version,
            user_agent,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_web_authed_with_client_at(
        &self,
        api_base: &str,
        endpoint: &str,
        mut body: Value,
        client_name: &str,
        client_id: &str,
        client_version: &str,
        user_agent: &str,
    ) -> Result<Value> {
        let (auth_gen, web, active_page_id) = {
            let auth = self.inner.auth.read();
            let auth_gen = self.auth_generation();
            let web = auth
                .web
                .clone()
                .filter(|w| has_valid_web_cookies(&w.cookies))
                .ok_or_else(|| YtError::AuthRequired("web sign-in required".into()))?;
            (auth_gen, web, auth.active_page_id.clone())
        };
        let cookie = format_cookie_header(&web.cookies);
        let authorization = build_sapisidhash_header(
            &web.cookies,
            YOUTUBE_ORIGIN,
            now_unix(),
            web.user_session_id.as_deref(),
        )
        .ok_or_else(|| YtError::AuthRequired("missing SAPISID cookie".into()))?;

        let mut ctx = self.web_context();
        ctx["client"]["clientName"] = json!(client_name);
        ctx["client"]["clientVersion"] = json!(client_version);
        if user_agent != crate::config::BROWSER_UA {
            ctx["client"]["userAgent"] = json!(user_agent);
        }
        let on_behalf = active_page_id
            .as_deref()
            .or(web.channel_syncid.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(page_id) = on_behalf {
            ctx["user"] = json!({ "onBehalfOfUser": page_id });
        }
        body["context"] = ctx;

        let clean_ep = endpoint.trim_start_matches('/');
        let url = format!("{api_base}/{clean_ep}?prettyPrint=false");
        let can_retry = crate::innertube::is_idempotent_innertube_endpoint(clean_ep);
        let mut retried = false;
        loop {
            if self.auth_generation() != auth_gen {
                return Err(YtError::AuthFailed(
                    "YouTube web session changed during request".into(),
                ));
            }
            let mut req = self
                .http_client()
                .post(&url)
                .header("User-Agent", user_agent)
                .header("Cookie", &cookie)
                .header("Authorization", &authorization)
                .header("Origin", YOUTUBE_ORIGIN)
                .header("X-Origin", YOUTUBE_ORIGIN)
                .header("Referer", "https://www.youtube.com/")
                .header("X-Goog-AuthUser", web.session_index.to_string())
                .header("X-Youtube-Bootstrap-Logged-In", "true")
                .header("X-YouTube-Client-Name", client_id)
                .header("X-YouTube-Client-Version", client_version);
            if let Some(page_id) = on_behalf {
                req = req.header("X-Goog-PageId", page_id);
            }

            let resp = match req.json(&body).send().await {
                Ok(r) => r,
                Err(e) if can_retry && !retried && !e.is_builder() => {
                    retried = true;
                    tokio::time::sleep(crate::innertube::INNERTUBE_RETRY_BACKOFF).await;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let status = resp.status().as_u16();
            let text_body = match resp.text().await {
                Ok(t) => t,
                Err(_) if can_retry && !retried => {
                    retried = true;
                    tokio::time::sleep(crate::innertube::INNERTUBE_RETRY_BACKOFF).await;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            if status == 401 || status == 403 {
                if status == 401 || clean_ep == "account/account_menu" {
                    tracing::warn!(
                        status,
                        endpoint = clean_ep,
                        "YouTube web session rejected credentials"
                    );
                    self.expire_web_session_if_gen(auth_gen).await;
                    return Err(YtError::AuthFailed(format!(
                        "YouTube refused the browser session (HTTP {status}). Connect it again."
                    )));
                }
                if self.auth_generation() == auth_gen && self.has_web_auth() {
                    tracing::warn!(
                        status,
                        endpoint = clean_ep,
                        "YouTube web session returned HTTP 403; verifying session"
                    );
                    match Box::pin(self.verify_web_session_at(api_base)).await {
                        Ok(false) => {
                            return Err(YtError::AuthFailed(
                                "YouTube refused the browser session (HTTP 403). Connect it again."
                                    .into(),
                            ));
                        }
                        Ok(true) | Err(_) => {
                            return Err(YtError::HttpStatus {
                                status,
                                url,
                                body: text_body.chars().take(300).collect(),
                            });
                        }
                    }
                }
                if !self.has_web_auth() {
                    return Err(YtError::AuthFailed(
                        "YouTube refused the browser session (HTTP 403). Connect it again.".into(),
                    ));
                }
                return Err(YtError::HttpStatus {
                    status,
                    url,
                    body: text_body.chars().take(300).collect(),
                });
            }
            if status >= 400 {
                if can_retry
                    && !retried
                    && crate::innertube::is_retryable_innertube_status(status)
                {
                    retried = true;
                    tokio::time::sleep(crate::innertube::INNERTUBE_RETRY_BACKOFF).await;
                    continue;
                }
                return Err(YtError::HttpStatus {
                    status,
                    url,
                    body: text_body.chars().take(300).collect(),
                });
            }
            let parsed: Value = serde_json::from_str(&text_body)?;
            if let Some(code) = json_auth_error_code(&parsed) {
                if code == 401 || clean_ep == "account/account_menu" {
                    tracing::warn!(
                        code,
                        endpoint = clean_ep,
                        "YouTube web API returned JSON auth error"
                    );
                    self.expire_web_session_if_gen(auth_gen).await;
                    return Err(YtError::AuthFailed(format!(
                        "YouTube refused the browser session (code {code}). Connect it again."
                    )));
                }
                let api_err = || {
                    let msg = parsed
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("YouTube denied permission for this request (code 403)");
                    YtError::Api(msg.to_string())
                };
                if self.auth_generation() == auth_gen && self.has_web_auth() {
                    tracing::warn!(
                        code,
                        endpoint = clean_ep,
                        "YouTube web API returned JSON 403; verifying session"
                    );
                    match Box::pin(self.verify_web_session_at(api_base)).await {
                        Ok(false) => {
                            return Err(YtError::AuthFailed(format!(
                                "YouTube refused the browser session (code {code}). Connect it again."
                            )));
                        }
                        Ok(true) | Err(_) => return Err(api_err()),
                    }
                }
                if !self.has_web_auth() {
                    return Err(YtError::AuthFailed(format!(
                        "YouTube refused the browser session (code {code}). Connect it again."
                    )));
                }
                return Err(api_err());
            }
            if response_indicates_logged_out(&parsed) {
                tracing::warn!(
                    endpoint = clean_ep,
                    "YouTube web API indicated logged_in=0 on authenticated request"
                );
                self.expire_web_session_if_gen(auth_gen).await;
                return Err(YtError::AuthFailed(
                    "YouTube browser session expired. Connect it again.".into(),
                ));
            }
            self.maybe_capture_visitor(&parsed);
            return Ok(parsed);
        }
    }

    pub async fn call_web_authed(&self, endpoint: &str, body: Value) -> Result<Value> {
        self.call_web_authed_with_client(
            endpoint,
            body,
            "WEB",
            "1",
            WEB_CLIENT_VERSION,
            crate::config::BROWSER_UA,
        )
        .await
    }

    pub async fn call_web_prefer_auth(&self, endpoint: &str, body: Value) -> Result<Value> {
        if self.has_web_auth() {
            match self.call_web_authed(endpoint, body.clone()).await {
                Ok(v) => return Ok(v),
                Err(YtError::AuthRequired(msg) | YtError::AuthFailed(msg)) => {
                    tracing::warn!(endpoint, error = %msg, "web auth failed, falling back to anonymous web");
                }
                Err(e) => return Err(e),
            }
        }
        self.call_web(endpoint, body).await
    }

    pub(crate) async fn call_web_or_tv_prefer_auth(
        &self,
        endpoint: &str,
        body: Value,
    ) -> Result<Value> {
        if self.has_web_auth() {
            match self.call_web_authed(endpoint, body.clone()).await {
                Ok(v) => return Ok(v),
                Err(YtError::AuthRequired(msg) | YtError::AuthFailed(msg)) => {
                    tracing::warn!(endpoint, error = %msg, "web auth failed, falling back");
                }
                Err(e) => return Err(e),
            }
        }
        if self.has_tv_auth() {
            match self.call_tv(endpoint, body.clone()).await {
                Ok(v) => return Ok(v),
                Err(YtError::AuthRequired(msg) | YtError::AuthFailed(msg)) => {
                    tracing::warn!(endpoint, error = %msg, "tv auth failed, falling back to anonymous web");
                }
                Err(e) => return Err(e),
            }
        }
        self.call_web(endpoint, body).await
    }

    async fn call_authed_web_or_tv(&self, endpoint: &str, body: Value) -> Result<Value> {
        if self.has_web_auth() {
            match self.call_web_authed(endpoint, body.clone()).await {
                Ok(v) => return Ok(v),
                Err(YtError::AuthRequired(_) | YtError::AuthFailed(_)) if self.has_tv_auth() => {}
                Err(e) => return Err(e),
            }
        }
        if self.has_tv_auth() {
            return self.call_tv(endpoint, body).await;
        }
        Err(YtError::AuthRequired("sign-in required".into()))
    }

    pub async fn notifications(&self) -> Result<(Vec<NotificationItem>, Option<String>)> {
        let r = self
            .call_web_authed(
                "notification/get_notification_menu",
                json!({ "notificationsMenuRequestType": "NOTIFICATIONS_MENU_REQUEST_TYPE_INBOX" }),
            )
            .await?;
        Ok(parse_notifications_response(&r))
    }

    pub async fn notifications_continue(
        &self,
        token: &str,
    ) -> Result<(Vec<NotificationItem>, Option<String>)> {
        let r = self
            .call_web_authed(
                "notification/get_notification_menu",
                json!({ "continuation": token }),
            )
            .await?;
        Ok(parse_notifications_response(&r))
    }

    pub async fn mark_notification_read(&self, params: &str) -> Result<()> {
        let r = self
            .call_web_authed(
                "notification/record_interactions",
                json!({ "serializedRecordNotificationInteractionsRequest": params }),
            )
            .await?;
        check_innertube_error(&r)
    }

    pub async fn dismiss_notification(&self, feedback_token: &str) -> Result<()> {
        let token = feedback_token.trim();
        if token.is_empty() {
            return Err(YtError::UnexpectedResponse(
                "notification dismiss token cannot be empty".into(),
            ));
        }
        let r = self
            .call_web_authed("feedback", json!({ "feedbackTokens": [token] }))
            .await?;
        check_innertube_error(&r)
    }

    pub async fn unseen_notification_count(&self) -> Result<u64> {
        let r = self
            .call_web_authed("notification/get_unseen_count", json!({}))
            .await?;
        let val = r
            .get("unseenCount")
            .or_else(|| r.pointer("/actions/0/updateNotificationsUnseenCountAction/unseenCount"));
        Ok(val
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .unwrap_or(0))
    }

    pub async fn home_feed(
        &self,
        chip_params: Option<&str>,
        chip_continuation: Option<&str>,
    ) -> Result<HomeFeedPage> {
        let clean_cont = chip_continuation.map(str::trim).filter(|c| !c.is_empty());
        let clean_params = chip_params.map(str::trim).filter(|p| !p.is_empty());
        let cache_key = if clean_cont.is_none() {
            let cfg = self.config();
            Some(format!(
                "home:{}:{}:{}:{}",
                self.auth_generation(),
                cfg.language,
                cfg.region,
                clean_params.unwrap_or(""),
            ))
        } else {
            None
        };
        if let Some(ref key) = cache_key
            && let Some(crate::PageCacheValue::HomeFeed(cached)) = self.page_cache_get(key)
        {
            return Ok(cached);
        }
        let body = if let Some(cont) = clean_cont {
            json!({ "continuation": cont })
        } else if let Some(p) = clean_params {
            json!({ "browseId": "FEwhat_to_watch", "params": p })
        } else {
            json!({ "browseId": "FEwhat_to_watch" })
        };
        let r = match self.call_web_or_tv_prefer_auth("browse", body).await {
            Ok(v) => v,
            Err(YtError::HttpStatus {
                status: 401 | 403, ..
            }) => return Ok(HomeFeedPage::default()),
            Err(e) => return Err(e),
        };

        let chips = parse_home_chips(&r);
        let page = collect_items(&r);
        let res = HomeFeedPage { chips, page };
        if let Some(key) = cache_key
            && (!res.page.items.is_empty() || !res.chips.is_empty())
        {
            self.page_cache_put(key, crate::PageCacheValue::HomeFeed(res.clone()));
        }
        Ok(res)
    }

    pub async fn authed_browse_continue(&self, token: &str) -> Result<Page> {
        let r = self
            .call_authed_web_or_tv("browse", json!({ "continuation": token }))
            .await?;
        self.harvest_history_removal_tokens(&r);
        Ok(collect_items(&r))
    }

    pub async fn subscriptions_feed(&self) -> Result<Page> {
        let r = self
            .call_authed_web_or_tv("browse", json!({ "browseId": "FEsubscriptions" }))
            .await?;
        Ok(collect_items(&r))
    }

    pub async fn subscribed_channels(&self) -> Result<Vec<ChannelItem>> {
        if self.has_web_auth() {
            let r = self
                .call_web_authed("browse", json!({ "browseId": "FEchannels" }))
                .await?;
            let first = collect_items(&r);
            let mut out = Vec::new();
            let mut seen = HashSet::new();
            for item in first.items {
                if let Item::Channel(ch) = item
                    && !ch.id.is_empty()
                    && seen.insert(ch.id.clone())
                {
                    out.push(ch);
                }
            }
            let mut cont = first.continuation;
            let mut seen_tokens = HashSet::new();
            for _ in 0..50 {
                let Some(token) = cont.take() else {
                    break;
                };
                if token.is_empty() || !seen_tokens.insert(token.clone()) {
                    break;
                }
                let Ok(next_page) = self.authed_browse_continue(&token).await else {
                    break;
                };
                let mut added_page = 0usize;
                for item in next_page.items {
                    if let Item::Channel(ch) = item
                        && !ch.id.is_empty()
                        && seen.insert(ch.id.clone())
                    {
                        out.push(ch);
                        added_page += 1;
                    }
                }
                if added_page == 0 {
                    break;
                }
                cont = next_page.continuation;
            }
            if !out.is_empty() || !self.has_tv_auth() {
                return Ok(out);
            }
        }
        if self.has_tv_auth() {
            let r = self
                .call_tv("browse", json!({ "browseId": "FEsubscriptions" }))
                .await?;
            return Ok(parse_tv_subscribed_channels(&r));
        }
        Err(YtError::AuthRequired(
            "sign-in required for subscribed channels".into(),
        ))
    }

    pub async fn remote_history_pages(&self, max_pages: usize) -> Result<Vec<VideoItem>> {
        let pages = max_pages.clamp(1, 10);
        let first = self.remote_history().await?;
        let mut videos = Vec::new();
        let mut seen = HashSet::new();
        for item in first.items {
            if let Item::Video(v) = item
                && !v.id.is_empty()
                && seen.insert(v.id.clone())
            {
                videos.push(v);
            }
        }
        let mut cont = first.continuation;
        let mut seen_tokens = HashSet::new();
        for _ in 1..pages {
            let Some(token) = cont.take() else {
                break;
            };
            if token.is_empty() || !seen_tokens.insert(token.clone()) {
                break;
            }
            let Ok(next) = self.authed_browse_continue(&token).await else {
                break;
            };
            let mut added = 0usize;
            for item in next.items {
                if let Item::Video(v) = item
                    && !v.id.is_empty()
                    && seen.insert(v.id.clone())
                {
                    videos.push(v);
                    added += 1;
                }
            }
            if added == 0 {
                break;
            }
            cont = next.continuation;
        }
        Ok(videos)
    }

    pub async fn remote_history(&self) -> Result<Page> {
        let r = self
            .call_authed_web_or_tv("browse", json!({ "browseId": "FEhistory" }))
            .await?;
        self.harvest_history_removal_tokens(&r);
        Ok(collect_items(&r))
    }

    pub async fn remote_history_search(&self, query: &str) -> Result<Page> {
        let r = self
            .call_authed_web_or_tv(
                "browse",
                json!({
                    "browseId": "FEhistory",
                    "query": query,
                }),
            )
            .await?;
        self.harvest_history_removal_tokens(&r);
        Ok(collect_items(&r))
    }

    pub async fn clear_remote_history(&self) -> Result<()> {
        let r = self
            .call_web_authed("browse", json!({ "browseId": "FEhistory" }))
            .await?;
        let tok = find_clear_history_feedback_token(&r).ok_or_else(|| {
            YtError::UnexpectedResponse(
                "clear watch history feedback token not found in FEhistory response".into(),
            )
        })?;
        let resp = self
            .call_web_authed("feedback", json!({ "feedbackTokens": [tok] }))
            .await?;
        check_innertube_error(&resp)?;
        self.inner.history_removal_tokens.lock().clear();
        Ok(())
    }

    pub async fn remove_from_remote_history(&self, video_id: &str) -> Result<()> {
        if !self.is_signed_in() {
            return Err(YtError::AuthRequired(
                "sign-in required to modify remote watch history".into(),
            ));
        }
        let token = self
            .inner
            .history_removal_tokens
            .lock()
            .get(video_id)
            .cloned()
            .ok_or_else(|| {
                YtError::UnexpectedResponse(
                    "history removal token not found; reload remote history first".into(),
                )
            })?;
        let r = self
            .call_authed_web_or_tv("feedback", json!({ "feedbackTokens": [token] }))
            .await?;
        check_innertube_error(&r)?;
        self.inner.history_removal_tokens.lock().remove(video_id);
        Ok(())
    }

    async fn collect_browse_playlists_paginated(&self, first_resp: &Value) -> Vec<PlaylistItem> {
        let mut out = collect_playlists(first_resp);
        let mut seen: HashSet<String> = out.iter().map(|p| p.id.clone()).collect();
        let mut cont = collect_items(first_resp).continuation;
        let mut seen_tokens = HashSet::new();
        for _ in 0..10 {
            let Some(token) = cont.take() else {
                break;
            };
            if token.is_empty() || !seen_tokens.insert(token.clone()) {
                break;
            }
            let Ok(next_resp) = self
                .call_authed_web_or_tv("browse", json!({ "continuation": token }))
                .await
            else {
                break;
            };
            let mut added = 0usize;
            for pl in collect_playlists(&next_resp) {
                if seen.insert(pl.id.clone()) {
                    out.push(pl);
                    added += 1;
                }
            }
            if added == 0 {
                break;
            }
            cont = extract_continuation(&next_resp);
        }
        out
    }

    pub async fn remote_playlists_detailed(&self) -> Result<RemotePlaylistsSnapshot> {
        if !self.is_signed_in() {
            return Err(YtError::AuthRequired(
                "sign-in required for remote playlists".into(),
            ));
        }

        fn merge_unique_playlists(
            dst: &mut Vec<PlaylistItem>,
            seen: &mut HashSet<String>,
            items: Vec<PlaylistItem>,
        ) {
            for pl in items {
                if !pl.id.is_empty() && seen.insert(pl.id.clone()) {
                    dst.push(pl);
                }
            }
        }

        let mut browsed = Vec::new();
        let mut seen = HashSet::new();

        let (agg_res, guide_res, memberships) = if self.has_web_auth() {
            let (agg, guide, mem) = tokio::join!(
                self.call_authed_web_or_tv("browse", json!({ "browseId": "FEplaylist_aggregation" })),
                self.call_web_authed("guide", json!({})),
                self.video_playlist_memberships("dQw4w9WgXcQ"),
            );
            (agg, Some(guide), mem.ok())
        } else {
            let agg = self
                .call_authed_web_or_tv("browse", json!({ "browseId": "FEplaylist_aggregation" }))
                .await;
            (agg, None, None)
        };
        match agg_res {
            Ok(ref r) => {
                let items = self.collect_browse_playlists_paginated(r).await;
                merge_unique_playlists(&mut browsed, &mut seen, items);
                if browsed.is_empty()
                    && let Ok(lib) = self
                        .call_authed_web_or_tv("browse", json!({ "browseId": "FElibrary" }))
                        .await
                {
                    let items = self.collect_browse_playlists_paginated(&lib).await;
                    merge_unique_playlists(&mut browsed, &mut seen, items);
                }
            }
            Err(first_err) => {
                let lib = self
                    .call_authed_web_or_tv("browse", json!({ "browseId": "FElibrary" }))
                    .await
                    .map_err(|_| first_err)?;
                let items = self.collect_browse_playlists_paginated(&lib).await;
                merge_unique_playlists(&mut browsed, &mut seen, items);
            }
        }

        if let Some(Ok(guide)) = guide_res {
            merge_unique_playlists(&mut browsed, &mut seen, parse_guide_playlists(&guide));
        }

        Ok(partition_remote_playlists(browsed, memberships))
    }

    pub async fn remote_playlists(&self) -> Result<Vec<PlaylistItem>> {
        let snapshot = self.remote_playlists_detailed().await?;
        let mut combined = Vec::with_capacity(snapshot.owned.len() + snapshot.saved.len());
        let mut seen = HashSet::new();
        for pl in snapshot.owned.into_iter().chain(snapshot.saved) {
            if seen.insert(pl.id.clone()) {
                combined.push(pl);
            }
        }
        Ok(combined)
    }

    pub async fn remote_search_history(&self) -> Result<Vec<String>> {
        let cfg = self.config();
        if self.has_tv_auth() {
            let token = self.refresh_tv_token().await?;
            let mut url =
                url::Url::parse("https://suggestqueries-clients6.youtube.com/complete/search")
                    .map_err(|e| YtError::UnexpectedResponse(e.to_string()))?;
            {
                let mut pairs = url.query_pairs_mut();
                pairs
                    .append_pair("client", "youtube-lr")
                    .append_pair("ds", "yt")
                    .append_pair("xhr", "t")
                    .append_pair("q", "")
                    .append_pair("hl", &cfg.language);
                if let Some(gl) = crate::config::effective_gl(&cfg.region) {
                    pairs.append_pair("gl", gl);
                }
            }
            let resp = self
                .http_client()
                .get(url)
                .header("Authorization", format!("Bearer {token}"))
                .header("User-Agent", TV_UA)
                .send()
                .await?;
            let status = resp.status().as_u16();
            let raw = resp.text().await?;
            if status >= 400 {
                return Ok(Vec::new());
            }
            return Ok(parse_search_history_json(&raw));
        }

        let web_opt = self.inner.auth.read().web.clone();
        if let Some(web) = web_opt
            && has_valid_web_cookies(&web.cookies)
        {
            let cookie = format_cookie_header(&web.cookies);
            if let Ok(mut url) =
                url::Url::parse("https://suggestqueries-clients6.youtube.com/complete/search")
            {
                {
                    let mut pairs = url.query_pairs_mut();
                    pairs
                        .append_pair("client", "youtube")
                        .append_pair("ds", "yt")
                        .append_pair("xhr", "t")
                        .append_pair("q", "")
                        .append_pair("hl", &cfg.language);
                    if let Some(gl) = crate::config::effective_gl(&cfg.region) {
                        pairs.append_pair("gl", gl);
                    }
                }
                if let Ok(resp) = self
                    .http_client()
                    .get(url)
                    .header("Cookie", cookie)
                    .header("Origin", YOUTUBE_ORIGIN)
                    .header("Referer", "https://www.youtube.com/")
                    .send()
                    .await
                    && resp.status().is_success()
                    && let Ok(raw) = resp.text().await
                {
                    return Ok(parse_search_history_json(&raw));
                }
            }
        }

        Ok(Vec::new())
    }

    pub async fn rate_video(&self, video_id: &str, rating: i8) -> Result<()> {
        let ep = if rating > 0 {
            "like/like"
        } else if rating < 0 {
            "like/dislike"
        } else {
            "like/removelike"
        };
        let r = self
            .call_authed_web_or_tv(ep, json!({ "target": { "videoId": video_id } }))
            .await?;
        check_innertube_error(&r)
    }

    pub async fn set_subscribed(&self, channel_id: &str, subscribe: bool) -> Result<()> {
        let (ep, params) = if subscribe {
            ("subscription/subscribe", "EgIIAhgA")
        } else {
            ("subscription/unsubscribe", "CgIIAhgA")
        };
        let r = self
            .call_authed_web_or_tv(
                ep,
                json!({
                    "channelIds": [channel_id],
                    "params": params,
                }),
            )
            .await?;
        check_innertube_error(&r)
    }

    pub async fn set_channel_notification_pref(&self, params: &str) -> Result<()> {
        let params = params.trim();
        if params.is_empty() {
            return Err(YtError::UnexpectedResponse(
                "notification preference params cannot be empty".into(),
            ));
        }
        let r = self
            .call_web_authed(
                "notification/modify_channel_preference",
                json!({ "params": params }),
            )
            .await?;
        check_innertube_error(&r)
    }

    pub async fn create_comment(
        &self,
        video_id: &str,
        comment_text: &str,
        server_params: Option<&str>,
    ) -> Result<Option<String>> {
        let params = server_params
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| encode_create_comment_params(video_id));
        let r = self
            .call_web_authed(
                "comment/create_comment",
                json!({
                    "commentText": comment_text,
                    "createCommentParams": params,
                }),
            )
            .await?;
        check_innertube_error(&r)?;
        Ok(extract_created_comment_id(&r))
    }

    pub async fn reply_comment(
        &self,
        reply_params: &str,
        reply_text: &str,
    ) -> Result<Option<String>> {
        let r = self
            .call_web_authed(
                "comment/create_comment_reply",
                json!({
                    "createReplyParams": reply_params,
                    "commentText": reply_text,
                }),
            )
            .await?;
        check_innertube_error(&r)?;
        Ok(extract_created_comment_id(&r))
    }

    pub async fn comment_action(&self, action_token: &str) -> Result<()> {
        let r = self
            .call_web_authed(
                "comment/perform_comment_action",
                json!({ "actions": [action_token] }),
            )
            .await?;
        check_innertube_error(&r)
    }

    pub async fn delete_comment(&self, action_token: &str) -> Result<()> {
        if action_token.trim().is_empty() {
            return Err(YtError::UnexpectedResponse(
                "comment delete token cannot be empty".into(),
            ));
        }
        self.comment_action(action_token).await
    }

    pub async fn update_comment(&self, update_params: &str, comment_text: &str) -> Result<()> {
        if update_params.trim().is_empty() {
            return Err(YtError::UnexpectedResponse(
                "comment update params cannot be empty".into(),
            ));
        }
        let r = self
            .call_web_authed(
                "comment/update_comment",
                json!({
                    "updateCommentParams": update_params,
                    "commentText": comment_text,
                }),
            )
            .await?;
        check_innertube_error(&r)
    }

    pub async fn vote_post_poll(&self, params: &str) -> Result<()> {
        if params.trim().is_empty() {
            return Err(YtError::UnexpectedResponse(
                "poll vote params cannot be empty".into(),
            ));
        }
        self.comment_action(params).await
    }

    pub async fn perform_post_action(&self, action_token: &str) -> Result<()> {
        if action_token.trim().is_empty() {
            return Err(YtError::UnexpectedResponse(
                "post action token cannot be empty".into(),
            ));
        }
        self.comment_action(action_token).await
    }

    pub async fn video_playlist_memberships(
        &self,
        video_id: &str,
    ) -> Result<Vec<(String, String, bool)>> {
        let r = self
            .call_web_authed(
                "playlist/get_add_to_playlist",
                json!({ "videoIds": [video_id] }),
            )
            .await?;
        check_innertube_error(&r)?;
        Ok(parse_playlist_memberships(&r))
    }

    pub async fn playlist_find_set_video_id(
        &self,
        playlist_id: &str,
        video_id: &str,
    ) -> Result<Option<String>> {
        let page = self.playlist(playlist_id).await?;
        if let Some(svid) = page
            .videos
            .iter()
            .find(|v| v.id == video_id)
            .and_then(|v| v.set_video_id.clone())
        {
            return Ok(Some(svid));
        }
        let mut next_tok = page.continuation;
        for _ in 0..20 {
            let Some(tok) = next_tok.take() else {
                break;
            };
            let cont = self.browse_continue(&tok).await?;
            for item in cont.items {
                if let Item::Video(v) = item
                    && v.id == video_id
                    && let Some(svid) = v.set_video_id
                {
                    return Ok(Some(svid));
                }
            }
            next_tok = cont.continuation;
        }
        Ok(None)
    }

    /// Reorders a playlist item via `browse/edit_playlist`.
    ///
    /// - When `predecessor_set_video_id` is `Some(pred)`, sends `ACTION_MOVE_VIDEO_AFTER`
    ///   with `setVideoId` and `movedSetVideoIdPredecessor`.
    /// - When `predecessor_set_video_id` is `None`, moves the item to the front via
    ///   `ACTION_MOVE_VIDEO_BEFORE` with `setVideoId` and optional `movedSetVideoIdSuccessor`
    ///   (resolved from the playlist's current first item).
    pub async fn playlist_move_video(
        &self,
        playlist_id: &str,
        set_video_id: &str,
        predecessor_set_video_id: Option<&str>,
    ) -> Result<()> {
        if !self.has_web_auth() {
            return Err(YtError::AuthRequired("web sign-in required".into()));
        }
        let first_set_video_id = if predecessor_set_video_id.is_none() {
            let page = self.playlist(playlist_id).await?;
            let first = page.videos.first().and_then(|v| v.set_video_id.clone());
            if first.as_deref() == Some(set_video_id) {
                return Ok(());
            }
            first
        } else {
            None
        };
        let action = build_playlist_move_action(
            set_video_id,
            predecessor_set_video_id,
            first_set_video_id.as_deref(),
        );
        let r = self
            .call_web_authed(
                "browse/edit_playlist",
                json!({
                    "playlistId": playlist_id,
                    "actions": [action],
                }),
            )
            .await?;
        check_innertube_error(&r)
    }

    pub async fn playlist_update_meta(
        &self,
        playlist_id: &str,
        description: Option<&str>,
        privacy: Option<PlaylistPrivacy>,
    ) -> Result<()> {
        if !self.has_web_auth() {
            return Err(YtError::AuthRequired("web sign-in required".into()));
        }
        let actions = build_playlist_update_meta_actions(description, privacy);
        if actions.is_empty() {
            return Ok(());
        }
        let r = self
            .call_web_authed(
                "browse/edit_playlist",
                json!({
                    "playlistId": playlist_id,
                    "actions": actions,
                }),
            )
            .await?;
        check_innertube_error(&r)
    }

    pub async fn playlist_create(
        &self,
        title: &str,
        privacy: PlaylistPrivacy,
        video_ids: &[&str],
    ) -> Result<String> {
        let mut payload = json!({
            "title": title,
            "privacyStatus": privacy.as_api_str(),
        });
        if !video_ids.is_empty() {
            payload["videoIds"] = json!(video_ids);
        }
        let r = self.call_web_authed("playlist/create", payload).await?;
        check_innertube_error(&r)?;
        r.get("playlistId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                YtError::UnexpectedResponse("playlistId missing in playlist/create response".into())
            })
    }

    pub async fn playlist_rename(&self, playlist_id: &str, name: &str) -> Result<()> {
        let r = self
            .call_web_authed(
                "browse/edit_playlist",
                json!({
                    "playlistId": playlist_id,
                    "actions": [{
                        "action": "ACTION_SET_PLAYLIST_NAME",
                        "playlistName": name,
                    }],
                }),
            )
            .await?;
        check_innertube_error(&r)
    }

    pub async fn playlist_add_videos(&self, playlist_id: &str, video_ids: &[&str]) -> Result<()> {
        if !self.has_web_auth() {
            return Err(YtError::AuthRequired("web sign-in required".into()));
        }
        if video_ids.is_empty() {
            return Ok(());
        }
        for chunk in video_ids.chunks(50) {
            let actions: Vec<Value> = chunk
                .iter()
                .map(|vid| json!({ "action": "ACTION_ADD_VIDEO", "addedVideoId": vid }))
                .collect();
            let r = self
                .call_web_authed(
                    "browse/edit_playlist",
                    json!({
                        "playlistId": playlist_id,
                        "actions": actions,
                    }),
                )
                .await?;
            check_innertube_error(&r)?;
        }
        Ok(())
    }

    pub async fn playlist_remove_videos(
        &self,
        playlist_id: &str,
        set_video_ids: &[&str],
    ) -> Result<()> {
        if !self.has_web_auth() {
            return Err(YtError::AuthRequired("web sign-in required".into()));
        }
        if set_video_ids.is_empty() {
            return Ok(());
        }
        let actions: Vec<Value> = set_video_ids
            .iter()
            .map(|svid| json!({ "action": "ACTION_REMOVE_VIDEO", "setVideoId": svid }))
            .collect();
        let r = self
            .call_web_authed(
                "browse/edit_playlist",
                json!({
                    "playlistId": playlist_id,
                    "actions": actions,
                }),
            )
            .await?;
        check_innertube_error(&r)
    }

    pub async fn playlist_remove_video_by_id(
        &self,
        playlist_id: &str,
        video_id: &str,
    ) -> Result<()> {
        if !self.has_web_auth() {
            return Err(YtError::AuthRequired("web sign-in required".into()));
        }
        let playlist_id = normalize_playlist_id(playlist_id);
        let fast_res = self
            .call_web_authed(
                "browse/edit_playlist",
                json!({
                    "playlistId": playlist_id,
                    "actions": [build_remove_video_by_id_action(video_id)],
                }),
            )
            .await
            .and_then(|r| check_innertube_error(&r));
        match fast_res {
            Ok(()) => Ok(()),
            Err(err @ (YtError::AuthRequired(_) | YtError::AuthFailed(_))) => Err(err),
            Err(_) => {
                if let Some(svid) = self.playlist_find_set_video_id(&playlist_id, video_id).await? {
                    self.playlist_remove_videos(&playlist_id, &[svid.as_str()])
                        .await?;
                }
                Ok(())
            }
        }
    }

    pub async fn playlist_delete(&self, playlist_id: &str) -> Result<()> {
        let r = self
            .call_web_authed("playlist/delete", json!({ "playlistId": playlist_id }))
            .await?;
        check_innertube_error(&r)
    }

    pub async fn playlist_save_to_library(&self, playlist_id: &str, save: bool) -> Result<()> {
        let ep = if save {
            "like/like"
        } else {
            "like/removelike"
        };
        let r = self
            .call_authed_web_or_tv(ep, json!({ "target": { "playlistId": playlist_id } }))
            .await?;
        check_innertube_error(&r)
    }

    pub async fn send_live_chat(
        &self,
        video_id: &str,
        channel_id: Option<&str>,
        message: &str,
        server_params: Option<&str>,
    ) -> Result<()> {
        let params = resolve_live_chat_params(video_id, channel_id, server_params)?;
        let client_id = format!(
            "yt{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let r = self
            .call_authed_web_or_tv(
                "live_chat/send_message",
                json!({
                    "params": params,
                    "clientMessageId": client_id,
                    "richMessage": { "textSegments": [{ "text": message }] },
                }),
            )
            .await?;
        check_innertube_error(&r)?;
        if let Some(err) = find(&r, "liveChatRestrictedParticipationRenderer")
            .or_else(|| find(&r, "errorMessage"))
        {
            let msg = text(err.get("message").unwrap_or(err));
            return Err(YtError::UnexpectedResponse(if msg.is_empty() {
                "YouTube did not accept the chat message".into()
            } else {
                msg
            }));
        }
        Ok(())
    }

    pub fn seed_signature_timestamp(&self, sts: u64, fetched_at_unix: u64) {
        let now = now_unix().max(0) as u64;
        if sts == 0 || now.saturating_sub(fetched_at_unix) >= STS_CACHE_TTL_SECS {
            return;
        }
        let epoch = self.network_epoch();
        *self.inner.sts_cache.lock() = Some((sts, Instant::now(), epoch, fetched_at_unix));
    }

    pub fn cached_signature_timestamp(&self) -> Option<(u64, u64)> {
        let epoch = self.network_epoch();
        let now = now_unix().max(0) as u64;
        let guard = self.inner.sts_cache.lock();
        let (sts, at, cached_epoch, fetched_at_unix) = (*guard)?;
        if sts > 0
            && cached_epoch == epoch
            && at.elapsed() < STS_CACHE_TTL
            && now.saturating_sub(fetched_at_unix) < STS_CACHE_TTL_SECS
        {
            Some((sts, fetched_at_unix))
        } else {
            None
        }
    }

    pub(crate) async fn signature_timestamp(&self) -> Option<u64> {
        let epoch = self.network_epoch();
        let now = now_unix().max(0) as u64;
        {
            let guard = self.inner.sts_cache.lock();
            if let Some((val, at, cached_epoch, fetched_at_unix)) = *guard
                && val > 0
                && cached_epoch == epoch
                && at.elapsed() < STS_CACHE_TTL
                && now.saturating_sub(fetched_at_unix) < STS_CACHE_TTL_SECS
            {
                return Some(val);
            }
        }
        let http = self.http_client();
        let api_resp = http
            .get("https://www.youtube.com/iframe_api")
            .send()
            .await
            .ok()?;
        if !api_resp.status().is_success() {
            return None;
        }
        let api = api_resp.text().await.ok()?;
        let player_id: String = api
            .split("/s/player/")
            .nth(1)
            .or_else(|| api.split(r"player\/").nth(1))?
            .chars()
            .take_while(|c| c.is_ascii_hexdigit())
            .collect();
        if player_id.is_empty() {
            return None;
        }
        let js_url =
            format!("https://www.youtube.com/s/player/{player_id}/player_ias.vflset/en_US/base.js");
        let js_resp = http.get(&js_url).send().await.ok()?;
        if !js_resp.status().is_success() {
            return None;
        }
        let js = js_resp.text().await.ok()?;
        let sts = ["signatureTimestamp:", "sts:"].iter().find_map(|k| {
            js.split(k).nth(1).and_then(|t| {
                t.trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<u64>()
                    .ok()
            })
        })?;
        if self.network_epoch() == epoch && sts > 0 {
            let fetched_at_unix = now_unix().max(0) as u64;
            *self.inner.sts_cache.lock() = Some((sts, Instant::now(), epoch, fetched_at_unix));
        }
        Some(sts)
    }

    pub async fn watchtime_begin(
        &self,
        video_id: &str,
        duration_secs: f64,
    ) -> Result<WatchtimeSession> {
        if !self.has_web_auth() {
            return Err(YtError::AuthRequired(
                "web sign-in required for watchtime reporting".into(),
            ));
        }
        let mut body = json!({
            "videoId": video_id,
            "racyCheckOk": true,
            "contentCheckOk": true,
        });
        if let Some(sts) = self.signature_timestamp().await {
            body["playbackContext"] = json!({
                "contentPlaybackContext": {
                    "signatureTimestamp": sts,
                    "html5Preference": "HTML5_PREF_WANTS",
                }
            });
        }
        let r = self.call_web_authed("player", body).await?;
        let playback_url = r
            .pointer("/playbackTracking/videostatsPlaybackUrl/baseUrl")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| YtError::UnexpectedResponse("no playback tracking URL".into()))?;
        let watchtime_url = r
            .pointer("/playbackTracking/videostatsWatchtimeUrl/baseUrl")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| YtError::UnexpectedResponse("no watchtime tracking URL".into()))?;
        if !is_youtube_https(&playback_url) || !is_youtube_https(&watchtime_url) {
            return Err(YtError::UnexpectedResponse(
                "unexpected stats host in player response".into(),
            ));
        }
        let len = r
            .pointer("/videoDetails/lengthSeconds")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|l| *l > 0.0)
            .unwrap_or(duration_secs);
        let cpn = generate_cpn();
        let now = now_unix();
        let sess = WatchtimeSession {
            video_id: video_id.to_string(),
            playback_url,
            watchtime_url,
            cpn,
            len,
            started_unix: now,
            last_ping_unix: now,
            last_cmt: 0.0,
            pings: 0,
            playing: true,
        };
        self.send_stats_ping(
            &sess,
            &sess.playback_url,
            &[
                ("cmt", "0".into()),
                ("rtn", "0".into()),
                ("state", "playing".into()),
            ],
        )
        .await?;
        Ok(sess)
    }

    pub async fn watchtime_ping(
        &self,
        sess: &mut WatchtimeSession,
        current_secs: f64,
        playing: bool,
        is_final: bool,
    ) -> Result<()> {
        if !is_youtube_https(&sess.watchtime_url) {
            return Err(YtError::UnexpectedResponse("unexpected stats host".into()));
        }
        let st = if current_secs >= sess.last_cmt && current_secs - sess.last_cmt < 120.0 {
            sess.last_cmt
        } else {
            current_secs
        };
        let rtn = ((now_unix() - sess.started_unix).max(0) as f64).max(1.0);
        let mut fields = vec![
            ("cmt", format!("{current_secs:.3}")),
            ("st", format!("{st:.3}")),
            ("et", format!("{current_secs:.3}")),
            (
                "state",
                if playing { "playing" } else { "paused" }.to_string(),
            ),
            ("rtn", format!("{rtn:.0}")),
            ("rti", format!("{rtn:.0}")),
            ("idpj", "-1".into()),
            ("ldpj", "-1".into()),
        ];
        if is_final {
            fields.push(("final", "1".into()));
        }
        self.send_stats_ping(sess, &sess.watchtime_url, &fields)
            .await?;
        sess.last_cmt = current_secs;
        sess.last_ping_unix = now_unix();
        sess.pings += 1;
        sess.playing = playing;
        Ok(())
    }

    async fn send_stats_ping(
        &self,
        sess: &WatchtimeSession,
        base: &str,
        fields: &[(&str, String)],
    ) -> Result<()> {
        if !is_youtube_https(base) {
            return Err(YtError::UnexpectedResponse("unexpected stats host".into()));
        }
        let (cookie, session_index, on_behalf) = {
            let auth = self.inner.auth.read();
            let web = auth
                .web
                .as_ref()
                .filter(|w| has_valid_web_cookies(&w.cookies))
                .ok_or_else(|| YtError::AuthRequired("web sign-in required".into()))?;
            let on_behalf = auth
                .active_page_id
                .as_deref()
                .or(web.channel_syncid.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            (
                format_cookie_header(&web.cookies),
                web.session_index.to_string(),
                on_behalf,
            )
        };
        let rt = (now_unix() - sess.started_unix).max(0) as f64;
        let mut add: Vec<(&str, String)> = vec![
            ("ver", "2".into()),
            ("cpn", sess.cpn.clone()),
            ("c", "WEB".into()),
            ("cver", WEB_CLIENT_VERSION.into()),
            ("cplayer", "UNIPLAYER".into()),
            ("cbr", "Chrome".into()),
            ("cbrver", "140.0.0.0".into()),
            ("cos", "Windows".into()),
            ("cosver", "10.0".into()),
            ("cplatform", "DESKTOP".into()),
            ("fs", "0".into()),
            ("volume", "100".into()),
            ("muted", "0".into()),
            ("lact", "1200".into()),
            ("len", format!("{:.3}", sess.len)),
            ("rt", format!("{rt:.3}")),
        ];
        add.extend(fields.iter().cloned());

        let mut parsed =
            url::Url::parse(base).map_err(|e| YtError::UnexpectedResponse(e.to_string()))?;
        let mut pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        for (k, v) in add {
            if let Some((_, existing)) = pairs.iter_mut().find(|(pk, _)| pk == k) {
                *existing = v;
            } else {
                pairs.push((k.to_string(), v));
            }
        }
        parsed.set_query(None);
        {
            let mut qp = parsed.query_pairs_mut();
            for (k, v) in &pairs {
                qp.append_pair(k, v);
            }
        }
        let final_url = parsed.to_string();
        if !is_youtube_https(&final_url) {
            return Err(YtError::UnexpectedResponse("unexpected stats host".into()));
        }

        let referer = format!("https://www.youtube.com/watch?v={}", sess.video_id);
        let mut req = self
            .http_client()
            .get(&final_url)
            .header("Cookie", cookie)
            .header("Referer", referer)
            .header("Origin", YOUTUBE_ORIGIN)
            .header("X-Goog-AuthUser", session_index);
        if let Some(page_id) = on_behalf {
            req = req.header("X-Goog-PageId", page_id);
        }
        let resp = req.send().await?;
        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            return Err(YtError::AuthFailed(format!(
                "YouTube refused watchtime ping (HTTP {status})"
            )));
        }
        if status >= 400 {
            let body = resp.text().await.unwrap_or_default();
            return Err(YtError::HttpStatus {
                status,
                url: final_url,
                body: body.chars().take(300).collect(),
            });
        }
        Ok(())
    }

    fn harvest_history_removal_tokens(&self, r: &Value) {
        const MAX_HISTORY_REMOVAL_TOKENS: usize = 512;
        let mut pairs = Vec::new();
        collect_history_removal_tokens(r, &mut pairs);
        if !pairs.is_empty() {
            let mut tokens = self.inner.history_removal_tokens.lock();
            for (k, v) in pairs {
                if tokens.len() >= MAX_HISTORY_REMOVAL_TOKENS && !tokens.contains_key(&k) {
                    let drop_count = tokens.len() / 2;
                    let old_keys: Vec<String> =
                        tokens.keys().take(drop_count).cloned().collect();
                    for old_k in old_keys {
                        tokens.remove(&old_k);
                    }
                }
                tokens.insert(k, v);
            }
        }
    }
}

pub(crate) fn format_cookie_header(cookies: &BTreeMap<String, String>) -> String {
    cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn generate_cpn() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut rng = rand::rng();
    (0..16)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}

pub(crate) fn check_innertube_error(r: &Value) -> Result<()> {
    if let Some(err) = r.get("error") {
        let code = err.get("code").and_then(Value::as_u64).unwrap_or(0);
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("YouTube returned an error");
        if code == 401 || code == 403 {
            return Err(YtError::AuthFailed(msg.to_string()));
        }
        if r.get("status").and_then(Value::as_str) == Some("STATUS_FAILED") {
            return Err(YtError::Api(msg.to_string()));
        }
        return Err(YtError::UnexpectedResponse(msg.to_string()));
    }
    if r.get("status").and_then(Value::as_str) == Some("STATUS_FAILED") {
        let msg = r
            .get("alerts")
            .and_then(Value::as_array)
            .and_then(|alerts| {
                alerts.iter().find_map(|a| {
                    a.get("alertRenderer")
                        .or_else(|| a.get("alertWithButtonRenderer"))
                        .and_then(|ar| opt_text(ar.get("text")))
                        .or_else(|| opt_text(a.get("text")))
                })
            })
            .or_else(|| opt_text(r.get("errorMessage")))
            .unwrap_or_else(|| "STATUS_FAILED".to_string());
        return Err(YtError::Api(msg));
    }
    Ok(())
}

pub fn is_channel_gone_error(err: &YtError) -> bool {
    if matches!(err, YtError::HttpStatus { status: 404 | 410, .. }) {
        return true;
    }
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("not found")
        || lower.contains("does not exist")
        || lower.contains("terminated")
        || lower.contains("no longer available")
}

fn extract_created_comment_id(r: &Value) -> Option<String> {
    r.pointer("/actions/0/createCommentAction/contents/commentThreadRenderer/comment/commentRenderer/commentId")
        .or_else(|| {
            r.pointer("/actions/0/createCommentReplyAction/contents/commentRenderer/commentId")
        })
        .or_else(|| {
            find(r, "commentEntityPayload").and_then(|p| p.pointer("/properties/commentId"))
        })
        .or_else(|| find(r, "commentViewModel").and_then(|c| c.get("commentId")))
        .or_else(|| find(r, "commentRenderer").and_then(|c| c.get("commentId")))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn parse_channel_switcher(r: &Value, default_session_index: u32) -> Vec<ChannelAccount> {
    let mut raw_items = Vec::new();
    find_all(r, "accountItem", &mut raw_items);
    find_all(r, "accountItemRenderer", &mut raw_items);

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in raw_items {
        let name = item.get("accountName").map(text).unwrap_or_default();
        if name.trim().is_empty() {
            continue;
        }
        let handle = item
            .get("channelHandle")
            .map(text)
            .filter(|s| !s.is_empty());
        let avatar = item.get("accountPhoto").and_then(best_thumb);
        let selected = item
            .get("isSelected")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let subscriber_text = item
            .get("accountByline")
            .map(text)
            .filter(|s| !s.is_empty());
        let page_id = extract_item_page_id(item);
        let session_index = extract_item_session_index(item).unwrap_or(default_session_index);

        let key = (name.clone(), page_id.clone(), session_index);
        if !seen.insert(key) {
            continue;
        }
        out.push(ChannelAccount {
            name,
            handle,
            avatar,
            page_id,
            session_index,
            selected,
            subscriber_text,
        });
    }
    out
}

fn extract_item_page_id(item: &Value) -> Option<String> {
    if let Some(pid) = find(item, "pageIdToken")
        .and_then(|t| t.get("pageId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(pid.to_string());
    }
    if let Some(ds) = find(item, "datasyncIdToken")
        .and_then(|t| t.get("datasyncIdToken"))
        .and_then(Value::as_str)
        && let (Some(pid), _) = parse_datasync_id(ds)
    {
        return Some(pid);
    }
    if let Some(pid) = find(item, "pageId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(pid.to_string());
    }
    if let Some(u) = find(item, "urlEndpoint")
        .and_then(|e| e.get("url"))
        .and_then(Value::as_str)
        && let Ok(parsed) = url::Url::parse(&format!("https://www.youtube.com{u}"))
        && let Some((_, v)) = parsed.query_pairs().find(|(k, _)| k == "pageid")
        && !v.is_empty()
    {
        return Some(v.into_owned());
    }
    None
}

fn extract_item_session_index(item: &Value) -> Option<u32> {
    if let Some(idx) = find(item, "sessionIndexToken")
        .and_then(|t| t.get("sessionIndex"))
        .or_else(|| find(item, "sessionIndex"))
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
    {
        return Some(idx as u32);
    }
    if let Some(u) = find(item, "urlEndpoint")
        .and_then(|e| e.get("url"))
        .and_then(Value::as_str)
        && let Ok(parsed) = url::Url::parse(&format!("https://www.youtube.com{u}"))
        && let Some((_, v)) = parsed.query_pairs().find(|(k, _)| k == "authuser")
        && let Ok(idx) = v.parse::<u32>()
    {
        return Some(idx);
    }
    None
}

fn channel_id_from_params(params: &str) -> Option<String> {
    let p = params.replace("%3D", "=").replace("%3d", "=");
    let p = p.trim_end_matches('=');
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(p)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(p))
        .ok()?;
    let s = String::from_utf8_lossy(&bytes);
    let i = s.find("UC")?;
    let id: String = s[i..].chars().take(24).collect();
    (id.len() == 24
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
    .then_some(id)
}

fn parse_tv_subscribed_channels(r: &Value) -> Vec<ChannelItem> {
    let mut tabs = Vec::new();
    find_all(r, "tabRenderer", &mut tabs);
    let mut out: Vec<ChannelItem> = Vec::new();
    for t in tabs {
        let Some(ep) = t
            .pointer("/endpoint/browseEndpoint")
            .or_else(|| find(t, "browseEndpoint"))
        else {
            continue;
        };
        let id = ep
            .get("browseId")
            .and_then(Value::as_str)
            .filter(|b| b.starts_with("UC"))
            .map(str::to_string)
            .or_else(|| {
                ep.get("params")
                    .and_then(Value::as_str)
                    .and_then(channel_id_from_params)
            });
        let Some(id) = id else { continue };
        if out.iter().any(|c| c.id == id) {
            continue;
        }
        let name = t.get("title").map(text).unwrap_or_default();
        let avatar = t.get("thumbnail").and_then(best_thumb);
        out.push(ChannelItem {
            id,
            name,
            avatar,
            ..Default::default()
        });
    }
    out
}

pub(crate) fn normalize_playlist_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("VL")
        && !rest.is_empty()
    {
        return rest.to_string();
    }
    trimmed.to_string()
}

pub(crate) fn parse_guide_playlists(r: &Value) -> Vec<PlaylistItem> {
    let mut entries = Vec::new();
    find_all(r, "guideEntryRenderer", &mut entries);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for entry in entries {
        let Some(browse_id) = entry
            .pointer("/navigationEndpoint/browseEndpoint/browseId")
            .and_then(Value::as_str)
            .map(str::trim)
        else {
            continue;
        };
        let Some(stripped) = browse_id.strip_prefix("VL").filter(|s| !s.is_empty()) else {
            continue;
        };
        if stripped == "WL" || stripped == "LL" {
            continue;
        }
        let title = opt_text(entry.get("formattedTitle"))
            .or_else(|| {
                entry
                    .pointer("/accessibility/accessibilityData/label")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
            })
            .unwrap_or_default();
        let thumbnail = entry.get("thumbnail").and_then(best_thumb);
        let id = stripped.to_string();
        if seen.insert(id.clone()) {
            out.push(PlaylistItem {
                id,
                title,
                thumbnail,
                ..Default::default()
            });
        }
    }
    out
}

pub(crate) fn partition_remote_playlists(
    browsed: Vec<PlaylistItem>,
    memberships: Option<Vec<(String, String, bool)>>,
) -> RemotePlaylistsSnapshot {
    let mut out = RemotePlaylistsSnapshot::default();
    let mut seen = HashSet::new();

    match memberships {
        Some(mems) => {
            let mut owned_ids = HashSet::new();
            let mut mem_entries = Vec::new();
            for (raw_id, title, _) in mems {
                let id = normalize_playlist_id(&raw_id);
                if id.is_empty() || id == "WL" || id == "LL" {
                    continue;
                }
                if owned_ids.insert(id.clone()) {
                    mem_entries.push((id, title));
                }
            }

            let mut seen_owned = HashSet::new();
            for mut pl in browsed {
                pl.id = normalize_playlist_id(&pl.id);
                if pl.id.is_empty() || pl.id == "WL" || pl.id == "LL" || !seen.insert(pl.id.clone()) {
                    continue;
                }
                if owned_ids.contains(&pl.id) {
                    seen_owned.insert(pl.id.clone());
                    out.owned.push(pl);
                } else {
                    out.saved.push(pl);
                }
            }

            for (id, title) in mem_entries {
                if seen_owned.insert(id.clone()) {
                    out.owned.push(PlaylistItem {
                        id,
                        title,
                        ..Default::default()
                    });
                }
            }
        }
        None => {
            for mut pl in browsed {
                pl.id = normalize_playlist_id(&pl.id);
                if pl.id.is_empty() || pl.id == "WL" || pl.id == "LL" || !seen.insert(pl.id.clone()) {
                    continue;
                }
                if pl.id.starts_with("PL") {
                    out.owned.push(pl);
                } else {
                    out.saved.push(pl);
                }
            }
        }
    }

    out
}

fn extract_continuation(val: &Value) -> Option<String> {
    match val {
        Value::Object(map) => {
            if let Some(tok) = map
                .get("continuationCommand")
                .and_then(|cc| cc.get("token"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return Some(tok.to_string());
            }
            if let Some(tok) = map
                .get("nextContinuationData")
                .and_then(|nc| nc.get("continuation"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return Some(tok.to_string());
            }
            map.values().find_map(extract_continuation)
        }
        Value::Array(arr) => arr.iter().find_map(extract_continuation),
        _ => None,
    }
}

fn collect_playlists(r: &Value) -> Vec<PlaylistItem> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for item in collect_items(r).items {
        if let Item::Playlist(mut pl) = item {
            pl.id = normalize_playlist_id(&pl.id);
            if !pl.id.is_empty() && seen.insert(pl.id.clone()) {
                out.push(pl);
            }
        }
    }

    let mut tiles = Vec::new();
    find_all(r, "tileRenderer", &mut tiles);
    for t in tiles {
        let ctype = t.get("contentType").and_then(Value::as_str).unwrap_or("");
        if ctype == "TILE_CONTENT_TYPE_PLAYLIST" {
            if let Some(pl) = parse_playlist_tile(t)
                && seen.insert(pl.id.clone())
            {
                out.push(pl);
            }
            continue;
        }
        if ctype == "TILE_CONTENT_TYPE_VIDEO"
            && let Some(video) = parse_tile(t)
            && let Some(pid) = t
                .pointer("/onSelectCommand/watchPlaylistEndpoint/playlistId")
                .or_else(|| t.pointer("/onSelectCommand/watchEndpoint/playlistId"))
                .and_then(Value::as_str)
                .map(normalize_playlist_id)
                .filter(|p| !p.is_empty())
            && seen.insert(pid.clone())
        {
            out.push(PlaylistItem {
                id: pid,
                title: video.title,
                thumbnail: Some(video.thumbnail),
                channel_name: (!video.channel_name.is_empty()).then_some(video.channel_name),
                channel_id: video.channel_id,
                video_count_text: None,
                first_video_id: Some(video.id),
            });
        }
    }
    out
}

fn parse_playlist_tile(t: &Value) -> Option<PlaylistItem> {
    if crate::json::is_ad(t) {
        return None;
    }
    let id = normalize_playlist_id(t.get("contentId").and_then(Value::as_str)?);
    if id.is_empty() {
        return None;
    }
    let md = t.pointer("/metadata/tileMetadataRenderer");
    let title = md
        .and_then(|m| opt_text(m.get("title")))
        .unwrap_or_default();
    let mut lines = Vec::new();
    if let Some(m) = md {
        find_all(m, "lineItemRenderer", &mut lines);
    }
    let sub: Vec<String> = lines
        .iter()
        .filter_map(|l| opt_text(l.get("text")))
        .filter(|s| s.trim() != "•")
        .collect();
    let thumbnail = t
        .pointer("/header/tileHeaderRenderer/thumbnail")
        .and_then(best_thumb);
    Some(PlaylistItem {
        id,
        title,
        thumbnail,
        channel_name: None,
        channel_id: None,
        video_count_text: (!sub.is_empty()).then(|| sub.join(" • ")),
        first_video_id: None,
    })
}

fn collect_history_removal_tokens(v: &Value, out: &mut Vec<(String, String)>) {
    match v {
        Value::Object(m) => {
            if let Some(tile) = m.get("tileRenderer") {
                if let Some(id) = tile
                    .pointer("/onSelectCommand/watchEndpoint/videoId")
                    .or_else(|| tile.get("contentId"))
                    .and_then(Value::as_str)
                    && let Some(tok) = find_history_feedback_token(tile)
                {
                    out.push((id.to_string(), tok));
                }
                return;
            }
            for k in [
                "videoRenderer",
                "compactVideoRenderer",
                "gridVideoRenderer",
                "videoWithContextRenderer",
            ] {
                if let Some(vr) = m.get(k) {
                    if let Some(id) = vr.get("videoId").and_then(Value::as_str)
                        && let Some(tok) = find_history_feedback_token(vr)
                    {
                        out.push((id.to_string(), tok));
                    }
                    return;
                }
            }
            if let Some(lockup) = m.get("lockupViewModel") {
                if let Some(id) = lockup.get("contentId").and_then(Value::as_str)
                    && let Some(tok) = find_history_feedback_token(lockup)
                {
                    out.push((id.to_string(), tok));
                }
                return;
            }
            m.values()
                .for_each(|x| collect_history_removal_tokens(x, out));
        }
        Value::Array(a) => a
            .iter()
            .for_each(|x| collect_history_removal_tokens(x, out)),
        _ => {}
    }
}

fn extract_feedback_token(v: &Value) -> Option<String> {
    v.pointer("/serviceEndpoint/feedbackEndpoint/feedbackToken")
        .or_else(|| {
            v.pointer(
                "/serviceEndpoint/confirmDialogEndpoint/content/confirmDialogRenderer/confirmButton/buttonRenderer/command/feedbackEndpoint/feedbackToken",
            )
        })
        .or_else(|| {
            v.pointer(
                "/serviceEndpoint/confirmDialogEndpoint/content/confirmDialogRenderer/confirmButton/buttonRenderer/serviceEndpoint/feedbackEndpoint/feedbackToken",
            )
        })
        .or_else(|| {
            v.pointer(
                "/rendererContext/commandContext/onTap/innertubeCommand/feedbackEndpoint/feedbackToken",
            )
        })
        .or_else(|| {
            v.pointer(
                "/rendererContext/commandContext/onTap/innertubeCommand/confirmDialogEndpoint/content/confirmDialogRenderer/confirmButton/buttonRenderer/command/feedbackEndpoint/feedbackToken",
            )
        })
        .or_else(|| find(v, "feedbackEndpoint").and_then(|fe| fe.get("feedbackToken")))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn has_delete_icon_type(v: &Value) -> bool {
    let icon = v
        .pointer("/icon/iconType")
        .or_else(|| find(v, "iconType"))
        .or_else(|| find(v, "imageName"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    matches!(icon, "DELETE" | "REMOVE" | "TRASH" | "CLOSE")
}

fn find_history_feedback_by_icon(v: &Value) -> Option<String> {
    match v {
        Value::Object(m) => {
            if let Some(item) = m.get("menuServiceItemRenderer") {
                let icon = item
                    .pointer("/icon/iconType")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if matches!(icon, "DELETE" | "REMOVE" | "TRASH")
                    && let Some(tok) = extract_feedback_token(item)
                {
                    return Some(tok);
                }
            }
            if let Some(btn) = m.get("buttonRenderer") {
                let icon = btn
                    .pointer("/icon/iconType")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if matches!(icon, "CLOSE" | "DELETE" | "REMOVE" | "TRASH")
                    && let Some(tok) = extract_feedback_token(btn)
                {
                    return Some(tok);
                }
            }
            if let Some(li) = m.get("listItemViewModel") {
                let has_icon = [
                    li.get("leadingImage"),
                    li.get("trailingImage"),
                    li.get("leadingAccessory"),
                    li.get("trailingAccessory"),
                ]
                .into_iter()
                .flatten()
                .any(has_delete_icon_type)
                    || has_delete_icon_type(li);
                if has_icon && let Some(tok) = extract_feedback_token(li) {
                    return Some(tok);
                }
            }
            m.values().find_map(find_history_feedback_by_icon)
        }
        Value::Array(a) => a.iter().find_map(find_history_feedback_by_icon),
        _ => None,
    }
}

fn find_history_feedback_by_label(v: &Value) -> Option<String> {
    match v {
        Value::Object(m) => {
            if let Some(item) = m.get("menuServiceItemRenderer") {
                let label = item
                    .get("text")
                    .map(text)
                    .unwrap_or_default()
                    .to_lowercase();
                if (label.contains("history") || label.contains("remove"))
                    && let Some(tok) = extract_feedback_token(item)
                {
                    return Some(tok);
                }
            }
            if let Some(btn) = m.get("buttonRenderer") {
                let label = btn
                    .get("tooltip")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        btn.pointer("/accessibilityData/accessibilityData/label")
                            .and_then(Value::as_str)
                    })
                    .unwrap_or_default()
                    .to_lowercase();
                if (label.contains("history") || label.contains("remove"))
                    && let Some(tok) = extract_feedback_token(btn)
                {
                    return Some(tok);
                }
            }
            if let Some(li) = m.get("listItemViewModel") {
                let label = li
                    .pointer("/title/content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_lowercase();
                if (label.contains("history") || label.contains("remove"))
                    && let Some(tok) = extract_feedback_token(li)
                {
                    return Some(tok);
                }
            }
            m.values().find_map(find_history_feedback_by_label)
        }
        Value::Array(a) => a.iter().find_map(find_history_feedback_by_label),
        _ => None,
    }
}

fn find_history_feedback_token(v: &Value) -> Option<String> {
    find_history_feedback_by_icon(v).or_else(|| find_history_feedback_by_label(v))
}

fn button_label_lower(btn: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(t) = opt_text(btn.get("text")) {
        parts.push(t);
    }
    if let Some(t) = btn.get("title").and_then(Value::as_str) {
        parts.push(t.to_string());
    }
    if let Some(t) = btn.get("tooltip").and_then(Value::as_str) {
        parts.push(t.to_string());
    }
    if let Some(t) = btn
        .pointer("/accessibilityData/accessibilityData/label")
        .or_else(|| btn.pointer("/accessibilityData/label"))
        .or_else(|| btn.get("accessibilityText"))
        .and_then(Value::as_str)
    {
        parts.push(t.to_string());
    }
    parts.join(" ").to_lowercase()
}

fn button_has_clear_icon(btn: &Value) -> bool {
    let icon = btn
        .pointer("/icon/iconType")
        .or_else(|| find(btn, "iconType"))
        .or_else(|| find(btn, "imageName"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    matches!(icon, "DELETE" | "TRASH" | "CLEAR")
}

fn find_clear_history_button_token(v: &Value, allow_icon_only: bool) -> Option<String> {
    match v {
        Value::Object(m) => {
            for k in ["buttonRenderer", "buttonViewModel"] {
                if let Some(btn) = m.get(k) {
                    let label = button_label_lower(btn);
                    if (label.contains("clear") || (allow_icon_only && button_has_clear_icon(btn)))
                        && let Some(tok) = extract_feedback_token(btn)
                    {
                        return Some(tok);
                    }
                }
            }
            for (k, child) in m {
                if matches!(
                    k.as_str(),
                    "videoRenderer"
                        | "compactVideoRenderer"
                        | "gridVideoRenderer"
                        | "videoWithContextRenderer"
                        | "lockupViewModel"
                        | "tileRenderer"
                ) {
                    continue;
                }
                if let Some(tok) = find_clear_history_button_token(child, allow_icon_only) {
                    return Some(tok);
                }
            }
            None
        }
        Value::Array(a) => a
            .iter()
            .find_map(|x| find_clear_history_button_token(x, allow_icon_only)),
        _ => None,
    }
}

pub(crate) fn find_clear_history_feedback_token(v: &Value) -> Option<String> {
    let mut action_bars = Vec::new();
    find_all(v, "browseFeedActionsRenderer", &mut action_bars);
    for bar in action_bars {
        if let Some(tok) = find_clear_history_button_token(bar, true) {
            return Some(tok);
        }
    }
    find_clear_history_button_token(v, false).or_else(|| {
        find_clear_history_button_token(v, true)
    })
}

pub(crate) fn parse_playlist_memberships(r: &Value) -> Vec<(String, String, bool)> {
    let mut nodes = Vec::new();
    find_all(r, "addToPlaylistOptionRenderer", &mut nodes);
    let mut out = Vec::with_capacity(nodes.len());
    for opt in nodes {
        let Some(playlist_id) = opt
            .get("playlistId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let title = opt.get("title").map(text).unwrap_or_default();
        let selected = opt.get("containsSelectedVideos").and_then(Value::as_str) == Some("ALL")
            || opt.get("isSelected").and_then(Value::as_bool) == Some(true);
        out.push((playlist_id.to_string(), title, selected));
    }
    out
}

pub(crate) fn build_playlist_move_action(
    set_video_id: &str,
    predecessor_set_video_id: Option<&str>,
    first_set_video_id: Option<&str>,
) -> Value {
    match predecessor_set_video_id.filter(|s| !s.is_empty()) {
        Some(pred) => json!({
            "action": "ACTION_MOVE_VIDEO_AFTER",
            "setVideoId": set_video_id,
            "movedSetVideoIdPredecessor": pred,
        }),
        None => {
            let mut action = json!({
                "action": "ACTION_MOVE_VIDEO_BEFORE",
                "setVideoId": set_video_id,
            });
            if let Some(succ) = first_set_video_id.filter(|s| !s.is_empty() && *s != set_video_id) {
                action["movedSetVideoIdSuccessor"] = json!(succ);
            }
            action
        }
    }
}

pub(crate) fn build_playlist_update_meta_actions(
    description: Option<&str>,
    privacy: Option<PlaylistPrivacy>,
) -> Vec<Value> {
    let mut actions = Vec::new();
    if let Some(desc) = description {
        actions.push(json!({
            "action": "ACTION_SET_PLAYLIST_DESCRIPTION",
            "playlistDescription": desc,
        }));
    }
    if let Some(priv_status) = privacy {
        actions.push(json!({
            "action": "ACTION_SET_PLAYLIST_PRIVACY",
            "playlistPrivacy": priv_status.as_api_str(),
        }));
    }
    actions
}

pub(crate) fn build_remove_video_by_id_action(video_id: &str) -> Value {
    json!({
        "action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID",
        "removedVideoId": video_id,
    })
}

pub(crate) fn resolve_live_chat_params(
    video_id: &str,
    channel_id: Option<&str>,
    server_params: Option<&str>,
) -> Result<String> {
    if let Some(p) = server_params.map(str::trim).filter(|p| !p.is_empty()) {
        return Ok(p.to_string());
    }
    let cid = channel_id
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .ok_or_else(|| {
            YtError::UnexpectedResponse(
                "channel_id or server_params required to send live chat".into(),
            )
        })?;
    Ok(encode_live_chat_params(cid, video_id))
}

fn browse_id_to_notification_target(id: &str) -> Option<NotificationTarget> {
    let trimmed = id.trim();
    if trimmed.is_empty() || crate::json::is_promo_browse_id(trimmed) {
        return None;
    }
    if let Some(list_id) = trimmed.strip_prefix("VL") {
        if list_id.is_empty() || crate::json::is_promo_browse_id(list_id) {
            return None;
        }
        return Some(NotificationTarget::Playlist(list_id.to_string()));
    }
    if trimmed.starts_with("PL")
        || trimmed.starts_with("OLAK5uy_")
        || trimmed.starts_with("RD")
        || trimmed.starts_with("UU")
        || trimmed.starts_with("WL")
        || trimmed.starts_with("LL")
    {
        return Some(NotificationTarget::Playlist(trimmed.to_string()));
    }
    Some(NotificationTarget::Channel(trimmed.to_string()))
}

fn parse_notification_target(ep: &Value) -> Option<NotificationTarget> {
    let from_single = |cmd: &Value| -> Option<NotificationTarget> {
        if let Some(id) = cmd
            .pointer("/watchEndpoint/videoId")
            .and_then(Value::as_str)
            .filter(|id| crate::json::is_valid_video_id(id))
        {
            return Some(NotificationTarget::Video(id.to_string()));
        }
        if let Some(id) = cmd
            .pointer("/reelWatchEndpoint/videoId")
            .and_then(Value::as_str)
            .filter(|id| crate::json::is_valid_video_id(id))
        {
            return Some(NotificationTarget::Short(id.to_string()));
        }
        if let Some(id) = cmd
            .pointer("/browseEndpoint/browseId")
            .and_then(Value::as_str)
        {
            return browse_id_to_notification_target(id);
        }
        if let Some(u) = cmd.pointer("/urlEndpoint/url").and_then(Value::as_str) {
            return Some(NotificationTarget::Url(u.to_string()));
        }
        None
    };

    if let Some(t) = from_single(ep) {
        return Some(t);
    }
    if let Some(cmds) = ep
        .pointer("/commandExecutorCommand/commands")
        .and_then(Value::as_array)
        && let Some(t) = cmds.iter().find_map(from_single)
    {
        return Some(t);
    }
    if let Some(id) = find(ep, "watchEndpoint")
        .and_then(|we| we.get("videoId"))
        .and_then(Value::as_str)
        .filter(|id| crate::json::is_valid_video_id(id))
    {
        return Some(NotificationTarget::Video(id.to_string()));
    }
    if let Some(id) = find(ep, "reelWatchEndpoint")
        .and_then(|re| re.get("videoId"))
        .and_then(Value::as_str)
        .filter(|id| crate::json::is_valid_video_id(id))
    {
        return Some(NotificationTarget::Short(id.to_string()));
    }
    if let Some(id) = find(ep, "browseEndpoint")
        .and_then(|be| be.get("browseId"))
        .and_then(Value::as_str)
    {
        return browse_id_to_notification_target(id);
    }
    find(ep, "urlEndpoint")
        .and_then(|ue| ue.get("url"))
        .and_then(Value::as_str)
        .map(|u| NotificationTarget::Url(u.to_string()))
}

fn extract_notification_dismiss_token(nr: &Value) -> Option<String> {
    let menu = nr.get("contextualMenu")?;
    let mut items = Vec::new();
    find_all(menu, "menuServiceItemRenderer", &mut items);
    find_all(menu, "menuNavigationItemRenderer", &mut items);
    for item in &items {
        let icon = item
            .pointer("/icon/iconType")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let label = item
            .get("text")
            .map(text)
            .unwrap_or_default()
            .to_lowercase();
        let looks_like_hide = matches!(
            icon,
            "NOTIFICATIONS_OFF" | "CLOSE" | "REMOVE" | "DELETE" | "VISIBILITY_OFF" | "HIDE"
        ) || label.contains("hide")
            || label.contains("dismiss")
            || label.contains("remove");
        if looks_like_hide
            && let Some(tok) = extract_feedback_token(item)
        {
            return Some(tok);
        }
    }
    if let Some(tok) = items.into_iter().find_map(extract_feedback_token) {
        return Some(tok);
    }
    find(menu, "hideNotificationAction")
        .and_then(|act| {
            act.get("feedbackToken")
                .or_else(|| find(act, "feedbackToken"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| extract_feedback_token(menu))
}

fn parse_notifications_response(r: &Value) -> (Vec<NotificationItem>, Option<String>) {
    let mut nodes = Vec::new();
    find_all(r, "notificationRenderer", &mut nodes);
    let mut items = Vec::with_capacity(nodes.len());
    for nr in nodes {
        if crate::json::is_ad(nr) {
            continue;
        }
        let nav = nr.get("navigationEndpoint");
        if nav.is_some_and(crate::json::is_promo_or_non_watch_command) {
            continue;
        }
        let title = opt_text(nr.get("shortMessage"))
            .or_else(|| opt_text(nr.get("primaryText")))
            .unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let id = nr
            .get("notificationId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let sent_time = opt_text(nr.get("sentTimeText"));
        let channel_avatar = nr.get("thumbnail").and_then(small_thumb);
        let thumbnail = nr.get("videoThumbnail").and_then(best_thumb);
        let target = nav.and_then(parse_notification_target);
        let video_id = match &target {
            Some(NotificationTarget::Video(id)) | Some(NotificationTarget::Short(id)) => {
                Some(id.clone())
            }
            _ => None,
        };
        let record_click_params = nr
            .pointer("/recordClickEndpoint/recordNotificationInteractionsEndpoint/serializedRecordNotificationInteractionsRequest")
            .or_else(|| nr.pointer("/recordClickEndpoint/serializedRecordNotificationInteractionsRequest"))
            .or_else(|| {
                find(nr, "recordNotificationInteractionsEndpoint")
                    .and_then(|e| e.get("serializedRecordNotificationInteractionsRequest"))
            })
            .and_then(Value::as_str)
            .map(str::to_string);
        let dismiss_token = extract_notification_dismiss_token(nr);
        let is_read = nr
            .get("read")
            .and_then(Value::as_bool)
            .or_else(|| nr.get("unread").and_then(Value::as_bool).map(|u| !u))
            .unwrap_or(false);
        items.push(NotificationItem {
            id,
            title,
            sent_time,
            thumbnail,
            video_id,
            channel_avatar,
            is_read,
            target,
            record_click_params,
            dismiss_token,
        });
    }
    let mut cont_nodes = Vec::new();
    find_all(r, "continuationItemRenderer", &mut cont_nodes);
    let continuation = cont_nodes
        .into_iter()
        .find_map(crate::innertube::continuation_token);
    (items, continuation)
}

fn parse_home_chips(r: &Value) -> Vec<HomeChip> {
    let mut chips = Vec::new();
    let mut chip_nodes = Vec::new();
    find_all(r, "chipCloudChipRenderer", &mut chip_nodes);
    for c in chip_nodes {
        let title = opt_text(c.get("text")).unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let selected = c
            .get("isSelected")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let params = c
            .pointer("/navigationEndpoint/browseEndpoint/params")
            .and_then(Value::as_str)
            .map(str::to_string);
        let continuation = c
            .pointer("/navigationEndpoint/continuationCommand/token")
            .or_else(|| c.pointer("/navigationEndpoint/continuationEndpoint/continuationCommand/token"))
            .or_else(|| c.pointer("/continuationEndpoint/continuationCommand/token"))
            .and_then(Value::as_str)
            .map(str::to_string);
        chips.push(HomeChip {
            title,
            params,
            continuation,
            selected,
        });
    }

    let mut vm_nodes = Vec::new();
    find_all(r, "chipViewModel", &mut vm_nodes);
    for c in vm_nodes {
        let title = c
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| opt_text(c.get("text")))
            .unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let selected = c
            .get("selected")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let params = c
            .pointer("/tapCommand/innertubeCommand/browseEndpoint/params")
            .or_else(|| c.pointer("/tapCommand/browseEndpoint/params"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let continuation = c
            .pointer("/tapCommand/innertubeCommand/continuationCommand/token")
            .or_else(|| c.pointer("/tapCommand/continuationCommand/token"))
            .or_else(|| {
                c.pointer("/tapCommand/innertubeCommand/continuationEndpoint/continuationCommand/token")
            })
            .and_then(Value::as_str)
            .map(str::to_string);
        chips.push(HomeChip {
            title,
            params,
            continuation,
            selected,
        });
    }
    chips
}

fn parse_search_history_json(raw: &str) -> Vec<String> {
    let clean = raw.trim().trim_start_matches(")]}'").trim();
    let Ok(v) = serde_json::from_str::<Value>(clean) else {
        return Vec::new();
    };
    v.get(1)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            e.as_array()
                .and_then(|a| a.first())
                .or(Some(e))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .filter(|q| !q.trim().is_empty())
        .collect()
}

#[cfg(feature = "browser-login")]
mod cdp {
    use super::{GOOGLE_SIGNIN_URL, has_valid_web_cookies};
    use crate::error::{Result, YtError};
    use base64::Engine;
    use rand::Rng;
    use serde_json::{Value, json};
    use sha1::{Digest, Sha1};
    use std::collections::{BTreeMap, HashSet};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    #[cfg(windows)]
    use std::path::Path;
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use tungstenite::Message;
    use tungstenite::protocol::{Role, WebSocket};

    const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

    #[cfg(windows)]
    pub(super) fn parse_command_exe_path(cmd: &str) -> Option<PathBuf> {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return None;
        }
        let exe = if let Some(rest) = trimmed.strip_prefix('"') {
            rest.split('"').next()?.trim()
        } else {
            let lower = trimmed.to_ascii_lowercase();
            if let Some(pos) = lower.find(".exe")
                && trimmed[pos + 4..]
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace)
            {
                trimmed[..pos + 4].trim()
            } else {
                trimmed.split_whitespace().next()?
            }
        };
        (!exe.is_empty()).then(|| PathBuf::from(exe))
    }

    #[cfg(windows)]
    pub(super) fn identify_chromium_browser(path: &Path) -> Option<&'static str> {
        let fname = path.file_name()?.to_str()?.to_ascii_lowercase();
        let full = path.to_string_lossy().to_ascii_lowercase();
        match fname.as_str() {
            "chrome.exe" => Some(if full.contains("chromium") {
                "Chromium"
            } else {
                "Google Chrome"
            }),
            "msedge.exe" => Some("Microsoft Edge"),
            "browser.exe" => {
                if full.contains("coccoc") {
                    Some("Cốc Cốc")
                } else if full.contains("yandex") {
                    Some("Yandex Browser")
                } else {
                    None
                }
            }
            "brave.exe" => Some("Brave"),
            "vivaldi.exe" => Some("Vivaldi"),
            "opera.exe" => Some(if full.contains("opera gx") {
                "Opera GX"
            } else {
                "Opera"
            }),
            "chromium.exe" => Some("Chromium"),
            "thorium.exe" => Some("Thorium"),
            "arc.exe" => Some("Arc"),
            _ => None,
        }
    }

    #[cfg(windows)]
    pub(super) fn windows_default_chromium_browser() -> Option<(String, PathBuf)> {
        const HKEY_CLASSES_ROOT: isize = (0x8000_0000u32 as i32) as isize;
        const HKEY_CURRENT_USER: isize = (0x8000_0001u32 as i32) as isize;
        const KEY_READ: u32 = 0x20019;
        const REG_SZ: u32 = 1;
        const REG_EXPAND_SZ: u32 = 2;

        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn RegOpenKeyExW(
                h_key: isize,
                lp_sub_key: *const u16,
                ul_options: u32,
                sam_desired: u32,
                phk_result: *mut isize,
            ) -> i32;
            fn RegQueryValueExW(
                h_key: isize,
                lp_value_name: *const u16,
                lp_reserved: *const u32,
                lp_type: *mut u32,
                lp_data: *mut u8,
                lpcb_data: *mut u32,
            ) -> i32;
            fn RegCloseKey(h_key: isize) -> i32;
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn ExpandEnvironmentStringsW(
                lp_src: *const u16,
                lp_dst: *mut u16,
                n_size: u32,
            ) -> u32;
        }

        fn to_wide(s: &str) -> Vec<u16> {
            s.encode_utf16().chain(Some(0)).collect()
        }

        fn read_reg_string(root: isize, subkey: &str, value_name: Option<&str>) -> Option<String> {
            let sub_w = to_wide(subkey);
            let val_w = value_name.map(to_wide);
            let val_ptr = val_w.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());

            let mut hkey: isize = 0;
            let open_rc = unsafe {
                RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &raw mut hkey)
            };
            if open_rc != 0 || hkey == 0 {
                return None;
            }

            let result = (|| {
                let mut reg_type: u32 = 0;
                let mut cb_data: u32 = 0;
                let probe_rc = unsafe {
                    RegQueryValueExW(
                        hkey,
                        val_ptr,
                        std::ptr::null(),
                        &raw mut reg_type,
                        std::ptr::null_mut(),
                        &raw mut cb_data,
                    )
                };
                if probe_rc != 0 || !matches!(reg_type, REG_SZ | REG_EXPAND_SZ) || cb_data == 0 {
                    return None;
                }

                let mut buf = vec![0u16; (cb_data as usize).div_ceil(2) + 1];
                let mut actual_bytes: u32 = (buf.len() * 2) as u32;
                let query_rc = unsafe {
                    RegQueryValueExW(
                        hkey,
                        val_ptr,
                        std::ptr::null(),
                        &raw mut reg_type,
                        buf.as_mut_ptr().cast::<u8>(),
                        &raw mut actual_bytes,
                    )
                };
                if query_rc != 0 {
                    return None;
                }

                let units = ((actual_bytes as usize) / 2).min(buf.len());
                let nul_pos = buf[..units].iter().position(|&c| c == 0).unwrap_or(units);
                if reg_type == REG_EXPAND_SZ {
                    let mut src = buf[..nul_pos].to_vec();
                    src.push(0);
                    let needed = unsafe {
                        ExpandEnvironmentStringsW(src.as_ptr(), std::ptr::null_mut(), 0)
                    };
                    if needed > 0 {
                        let mut expanded = vec![0u16; needed as usize];
                        let written = unsafe {
                            ExpandEnvironmentStringsW(
                                src.as_ptr(),
                                expanded.as_mut_ptr(),
                                needed,
                            )
                        };
                        if written > 0 && (written as usize) <= expanded.len() {
                            let end = expanded
                                .iter()
                                .position(|&c| c == 0)
                                .unwrap_or(expanded.len());
                            return Some(String::from_utf16_lossy(&expanded[..end]));
                        }
                    }
                }
                Some(String::from_utf16_lossy(&buf[..nul_pos]))
            })();

            unsafe {
                let _ = RegCloseKey(hkey);
            }
            result
        }

        let prog_id = read_reg_string(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoiceLatest\ProgId",
            Some("ProgId"),
        )
        .or_else(|| {
            read_reg_string(
                HKEY_CURRENT_USER,
                r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
                Some("ProgId"),
            )
        })?;
        let prog_id = prog_id.trim();
        if prog_id.is_empty() {
            return None;
        }

        let cmd = read_reg_string(
            HKEY_CURRENT_USER,
            &format!(r"Software\Classes\{prog_id}\shell\open\command"),
            None,
        )
        .or_else(|| read_reg_string(HKEY_CLASSES_ROOT, &format!(r"{prog_id}\shell\open\command"), None))?;

        let exe = parse_command_exe_path(&cmd)?;
        if !exe.is_file() {
            return None;
        }
        let name = identify_chromium_browser(&exe)?;
        Some((name.to_string(), exe))
    }

    pub(super) fn detect_browsers() -> Vec<(String, PathBuf)> {
        let mut found = Vec::new();
        let mut seen_paths = HashSet::new();
        let mut push_unique = |name: String, path: PathBuf| {
            if !path.is_file() {
                return;
            }
            let key = path.to_string_lossy().to_ascii_lowercase();
            if seen_paths.insert(key) {
                found.push((name, path));
            }
        };

        #[cfg(windows)]
        {
            if let Some((name, exe)) = windows_default_chromium_browser() {
                push_unique(name, exe);
            }
            let pf =
                std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
            let pf86 = std::env::var("ProgramFiles(x86)")
                .unwrap_or_else(|_| r"C:\Program Files (x86)".into());
            let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
            let candidates = [
                ("Google Chrome", format!(r"{pf}\Google\Chrome\Application\chrome.exe")),
                ("Google Chrome", format!(r"{pf86}\Google\Chrome\Application\chrome.exe")),
                ("Google Chrome", format!(r"{local}\Google\Chrome\Application\chrome.exe")),
                ("Microsoft Edge", format!(r"{pf86}\Microsoft\Edge\Application\msedge.exe")),
                ("Microsoft Edge", format!(r"{pf}\Microsoft\Edge\Application\msedge.exe")),
                ("Cốc Cốc", format!(r"{local}\CocCoc\Browser\Application\browser.exe")),
                ("Cốc Cốc", format!(r"{pf}\CocCoc\Browser\Application\browser.exe")),
                ("Cốc Cốc", format!(r"{pf86}\CocCoc\Browser\Application\browser.exe")),
                ("Brave", format!(r"{pf}\BraveSoftware\Brave-Browser\Application\brave.exe")),
                ("Brave", format!(r"{local}\BraveSoftware\Brave-Browser\Application\brave.exe")),
                ("Vivaldi", format!(r"{local}\Vivaldi\Application\vivaldi.exe")),
                ("Vivaldi", format!(r"{pf}\Vivaldi\Application\vivaldi.exe")),
                ("Opera", format!(r"{local}\Programs\Opera\opera.exe")),
                ("Opera", format!(r"{pf}\Opera\opera.exe")),
                ("Opera GX", format!(r"{local}\Programs\Opera GX\opera.exe")),
                ("Chromium", format!(r"{local}\Chromium\Application\chrome.exe")),
            ];
            for (n, p) in candidates {
                push_unique(n.to_string(), PathBuf::from(p));
            }
        }
        #[cfg(target_os = "macos")]
        {
            let mac_candidates = [
                (
                    "Google Chrome",
                    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                ),
                (
                    "Microsoft Edge",
                    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
                ),
                ("Cốc Cốc", "/Applications/CocCoc.app/Contents/MacOS/CocCoc"),
                (
                    "Brave",
                    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
                ),
                (
                    "Chromium",
                    "/Applications/Chromium.app/Contents/MacOS/Chromium",
                ),
                (
                    "Vivaldi",
                    "/Applications/Vivaldi.app/Contents/MacOS/Vivaldi",
                ),
                ("Opera", "/Applications/Opera.app/Contents/MacOS/Opera"),
                ("Arc", "/Applications/Arc.app/Contents/MacOS/Arc"),
            ];
            for (n, p) in mac_candidates {
                push_unique(n.to_string(), PathBuf::from(p));
            }
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let names = [
                ("Google Chrome", "google-chrome"),
                ("Google Chrome", "google-chrome-stable"),
                ("Chromium", "chromium"),
                ("Chromium", "chromium-browser"),
                ("Brave", "brave-browser"),
                ("Brave", "brave"),
                ("Microsoft Edge", "microsoft-edge"),
                ("Microsoft Edge", "microsoft-edge-stable"),
                ("Vivaldi", "vivaldi"),
                ("Opera", "opera"),
            ];
            if let Some(path) = std::env::var_os("PATH") {
                for (n, bin) in names {
                    for dir in std::env::split_paths(&path) {
                        push_unique(n.to_string(), dir.join(bin));
                    }
                }
            }
        }
        found
    }

    pub(super) fn find_browser() -> Option<(String, PathBuf)> {
        detect_browsers().into_iter().next()
    }

    fn http_get_local_json(port: u16, path: &str) -> Result<Value> {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .map_err(|e| YtError::AuthFailed(format!("CDP HTTP connect failed: {e}")))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|e| YtError::AuthFailed(format!("CDP HTTP write failed: {e}")))?;

        let mut buf = Vec::with_capacity(4096);
        let mut tmp = [0u8; 1024];
        let header_end = loop {
            let n = stream
                .read(&mut tmp)
                .map_err(|e| YtError::AuthFailed(format!("CDP HTTP read failed: {e}")))?;
            if n == 0 {
                return Err(YtError::AuthFailed("CDP HTTP EOF before headers".into()));
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
            if buf.len() > 32 * 1024 {
                return Err(YtError::AuthFailed("CDP HTTP headers too large".into()));
            }
        };

        let headers = String::from_utf8_lossy(&buf[..header_end]);
        let content_len = headers.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        });
        let is_chunked = headers.lines().any(|line| {
            line.split_once(':').is_some_and(|(k, v)| {
                k.trim().eq_ignore_ascii_case("transfer-encoding")
                    && v.to_ascii_lowercase().contains("chunked")
            })
        });

        let body_start = header_end + 4;
        if let Some(len) = content_len {
            while buf.len() - body_start < len {
                let n = stream
                    .read(&mut tmp)
                    .map_err(|e| YtError::AuthFailed(format!("CDP body read failed: {e}")))?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let slice = &buf[body_start..(body_start + len).min(buf.len())];
            return Ok(serde_json::from_slice(slice)?);
        }

        let _ = stream.read_to_end(&mut buf);
        let raw_body = &buf[body_start..];
        let decoded = if is_chunked {
            decode_chunked(raw_body)
        } else {
            raw_body.to_vec()
        };
        Ok(serde_json::from_slice(&decoded)?)
    }

    fn decode_chunked(raw: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut pos = 0;
        while pos < raw.len() {
            let Some(rel_crlf) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
                break;
            };
            let size_line = String::from_utf8_lossy(&raw[pos..pos + rel_crlf]);
            let size_hex = size_line.split(';').next().unwrap_or("").trim();
            let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
                break;
            };
            pos += rel_crlf + 2;
            if chunk_len == 0 || pos + chunk_len > raw.len() {
                break;
            }
            out.extend_from_slice(&raw[pos..pos + chunk_len]);
            pos += chunk_len + 2;
        }
        out
    }

    fn ws_connect(ws_url: &str, port: u16) -> Result<WebSocket<TcpStream>> {
        let parsed = url::Url::parse(ws_url)
            .map_err(|e| YtError::AuthFailed(format!("invalid CDP ws URL: {e}")))?;
        let host = parsed.host_str().unwrap_or("127.0.0.1");
        let target_port = parsed.port().unwrap_or(port);
        let path = if let Some(q) = parsed.query() {
            format!("{}?{q}", parsed.path())
        } else {
            parsed.path().to_string()
        };

        let mut stream = TcpStream::connect(("127.0.0.1", target_port))
            .map_err(|e| YtError::AuthFailed(format!("CDP WS connect failed: {e}")))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

        let key_bytes: [u8; 16] = rand::rng().random();
        let key = base64::engine::general_purpose::STANDARD.encode(key_bytes);
        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host}:{target_port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|e| YtError::AuthFailed(format!("CDP WS handshake write failed: {e}")))?;

        let mut buf = Vec::with_capacity(1024);
        let mut tmp = [0u8; 512];
        let end = loop {
            let n = stream
                .read(&mut tmp)
                .map_err(|e| YtError::AuthFailed(format!("CDP WS handshake read failed: {e}")))?;
            if n == 0 {
                return Err(YtError::AuthFailed("CDP WS handshake EOF".into()));
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
            if buf.len() > 16 * 1024 {
                return Err(YtError::AuthFailed("CDP WS handshake headers too large".into()));
            }
        };

        let head = String::from_utf8_lossy(&buf[..end]);
        let mut lines = head.lines();
        let status_line = lines.next().unwrap_or("");
        if !status_line.contains(" 101 ") {
            return Err(YtError::AuthFailed(format!(
                "CDP WS upgrade rejected: {status_line}"
            )));
        }

        let mut expected_input = Vec::with_capacity(key.len() + WS_GUID.len());
        expected_input.extend_from_slice(key.as_bytes());
        expected_input.extend_from_slice(WS_GUID.as_bytes());
        let expected_accept = base64::engine::general_purpose::STANDARD
            .encode(Sha1::digest(&expected_input));

        let accept_ok = lines.any(|line| {
            line.split_once(':').is_some_and(|(k, v)| {
                k.trim().eq_ignore_ascii_case("sec-websocket-accept")
                    && v.trim() == expected_accept
            })
        });
        if !accept_ok {
            return Err(YtError::AuthFailed(
                "CDP WS handshake missing valid Sec-WebSocket-Accept".into(),
            ));
        }

        let leftover = buf[end + 4..].to_vec();
        Ok(WebSocket::from_partially_read(
            stream,
            leftover,
            Role::Client,
            None,
        ))
    }

    fn cdp_cookies(port: u16) -> Result<Vec<Value>> {
        let ver = http_get_local_json(port, "/json/version")?;
        let ws = ver
            .get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .ok_or_else(|| YtError::AuthFailed("no debugger url".into()))?;
        let mut sock = ws_connect(ws, port)?;
        sock.send(Message::text(
            json!({ "id": 1, "method": "Storage.getCookies" }).to_string(),
        ))
        .map_err(|e| YtError::AuthFailed(format!("CDP send failed: {e}")))?;
        loop {
            let msg = sock
                .read()
                .map_err(|e| YtError::AuthFailed(format!("CDP read failed: {e}")))?;
            match msg {
                Message::Text(t) => {
                    let v: Value = serde_json::from_str(t.as_str())?;
                    if v.get("id").and_then(Value::as_i64) == Some(1) {
                        let _ = sock.close(None);
                        if let Some(err) = v.get("error") {
                            let msg = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("CDP Storage.getCookies failed");
                            return Err(YtError::AuthFailed(format!("CDP error: {msg}")));
                        }
                        return Ok(v
                            .pointer("/result/cookies")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default());
                    }
                }
                Message::Close(_) => {
                    return Err(YtError::AuthFailed("CDP socket closed".into()));
                }
                _ => {}
            }
        }
    }

    fn cdp_close(port: u16) {
        let Ok(ver) = http_get_local_json(port, "/json/version") else {
            return;
        };
        let Some(ws) = ver.get("webSocketDebuggerUrl").and_then(Value::as_str) else {
            return;
        };
        if let Ok(mut sock) = ws_connect(ws, port) {
            let _ = sock.send(Message::text(
                json!({ "id": 2, "method": "Browser.close" }).to_string(),
            ));
            let _ = sock.flush();
        }
    }

    fn cdp_has_settled_youtube_target(port: u16) -> bool {
        let Ok(Value::Array(targets)) = http_get_local_json(port, "/json/list") else {
            return false;
        };
        targets.iter().any(|t| {
            let is_page = t
                .get("type")
                .and_then(Value::as_str)
                .is_none_or(|ty| ty == "page");
            if !is_page {
                return false;
            }
            let Some(raw_url) = t.get("url").and_then(Value::as_str) else {
                return false;
            };
            let Ok(parsed) = url::Url::parse(raw_url) else {
                return false;
            };
            let Some(host) = parsed.host_str() else {
                return false;
            };
            let is_yt_host = host == "youtube.com" || host.ends_with(".youtube.com");
            let path = parsed.path();
            is_yt_host
                && host != "accounts.google.com"
                && !path.starts_with("/signin")
                && !path.contains("AccountChooser")
        })
    }

    pub(super) fn is_blank_or_newtab_url(url: &str) -> bool {
        let u = url.trim().to_ascii_lowercase();
        u.is_empty()
            || u == "about:blank"
            || u.starts_with("chrome://newtab")
            || u.starts_with("edge://newtab")
            || u.starts_with("coccoc://newtab")
            || u.starts_with("brave://newtab")
            || u.starts_with("vivaldi://newtab")
            || u.starts_with("opera://startpage")
            || u.ends_with("://newtab")
            || u.ends_with("://newtab/")
    }

    fn cdp_ensure_signin_page(port: u16) -> bool {
        let Ok(Value::Array(targets)) = http_get_local_json(port, "/json/list") else {
            return false;
        };
        let Some(page) = targets.iter().find(|t| {
            t.get("type")
                .and_then(Value::as_str)
                .is_none_or(|ty| ty == "page")
        }) else {
            return false;
        };
        let title = page
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let url = page.get("url").and_then(Value::as_str).unwrap_or("");
        if !title.is_empty() && !is_blank_or_newtab_url(url) {
            return true;
        }
        let Some(ws) = page.get("webSocketDebuggerUrl").and_then(Value::as_str) else {
            return false;
        };
        if let Ok(mut sock) = ws_connect(ws, port) {
            let sent = sock
                .send(Message::text(
                    json!({
                        "id": 3,
                        "method": "Page.navigate",
                        "params": { "url": GOOGLE_SIGNIN_URL }
                    })
                    .to_string(),
                ))
                .is_ok();
            let _ = sock.flush();
            let _ = sock.close(None);
            return sent;
        }
        false
    }

    fn youtube_cookies(list: &[Value]) -> BTreeMap<String, String> {
        let now = crate::json::now_unix();
        let mut ranked: BTreeMap<String, (u8, String)> = BTreeMap::new();
        for c in list {
            let raw_domain = c
                .get("domain")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let domain = raw_domain.trim_start_matches('.');
            if domain != "youtube.com" && !domain.ends_with(".youtube.com") {
                continue;
            }
            if let Some(exp) = c.get("expires").and_then(Value::as_f64)
                && exp > 0.0
                && (exp as i64) <= now
            {
                continue;
            }
            let score = super::youtube_cookie_domain_score(&raw_domain);
            if let (Some(n), Some(v)) = (
                c.get("name").and_then(Value::as_str),
                c.get("value").and_then(Value::as_str),
            ) && !n.is_empty()
            {
                let replace = ranked
                    .get(n)
                    .is_none_or(|(prev_score, _)| score >= *prev_score);
                if replace {
                    ranked.insert(n.to_string(), (score, v.to_string()));
                }
            }
        }
        ranked.into_iter().map(|(k, (_, v))| (k, v)).collect()
    }

    pub(super) fn run_browser_login_blocking(
        exe: PathBuf,
        profile_dir: PathBuf,
        proxy_url: Option<String>,
        cancel: Arc<AtomicBool>,
    ) -> Result<BTreeMap<String, String>> {
        let _ = std::fs::remove_dir_all(profile_dir.join("Default").join("Sessions"));
        std::fs::create_dir_all(&profile_dir)
            .map_err(|e| YtError::AuthFailed(format!("failed to create browser profile: {e}")))?;

        let port = TcpListener::bind(("127.0.0.1", 0))
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
            .map_err(|e| YtError::AuthFailed(format!("failed to bind CDP port: {e}")))?;

        let mut cmd = Command::new(&exe);
        cmd.arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg(format!("--remote-debugging-port={port}"))
            .arg("--remote-allow-origins=*")
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-sync",
                "--disable-extensions",
            ])
            .arg(GOOGLE_SIGNIN_URL);
        if let Some(p) = proxy_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg(format!("--proxy-server={p}"));
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| YtError::AuthFailed(format!("could not start browser: {e}")))?;

        let started = Instant::now();
        let mut settled_since: Option<Instant> = None;
        let mut child_exited_at: Option<Instant> = None;
        let mut cdp_unreachable_since: Option<Instant> = None;
        let mut cdp_ever_connected = false;
        let mut cdp_connected_at: Option<Instant> = None;
        let mut signin_nav_checked = false;
        let result = loop {
            for _ in 0..5 {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            if cancel.load(Ordering::Relaxed) {
                break Err(YtError::AuthFailed("cancelled".into()));
            }
            if child_exited_at.is_none() && matches!(child.try_wait(), Ok(Some(_))) {
                child_exited_at = Some(Instant::now());
            }
            if started.elapsed() > Duration::from_secs(20 * 60) {
                break Err(YtError::Timeout);
            }
            let list = match cdp_cookies(port) {
                Ok(list) => {
                    cdp_ever_connected = true;
                    cdp_connected_at.get_or_insert_with(Instant::now);
                    cdp_unreachable_since = None;
                    list
                }
                Err(err) => {
                    settled_since = None;
                    tracing::debug!(error = %err, "CDP cookie poll failed");
                    if http_get_local_json(port, "/json/version").is_ok() {
                        cdp_ever_connected = true;
                        cdp_connected_at.get_or_insert_with(Instant::now);
                        cdp_unreachable_since = None;
                    } else {
                        let unreachable_since =
                            *cdp_unreachable_since.get_or_insert_with(Instant::now);
                        let grace = Duration::from_secs(if cdp_ever_connected { 2 } else { 8 });
                        if child_exited_at.is_some() && unreachable_since.elapsed() >= grace {
                            break Err(YtError::AuthFailed(
                                "The browser was closed before sign-in finished.".into(),
                            ));
                        }
                    }
                    continue;
                }
            };
            if !signin_nav_checked
                && cdp_connected_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(2))
                && cdp_ensure_signin_page(port)
            {
                signin_nav_checked = true;
            }
            let cookies = youtube_cookies(&list);
            let ready = has_valid_web_cookies(&cookies)
                && cookies.get("LOGIN_INFO").is_some_and(|v| !v.is_empty())
                && (cookies.get("SAPISID").is_some_and(|v| !v.is_empty())
                    || cookies
                        .get("__Secure-1PAPISID")
                        .is_some_and(|v| !v.is_empty()))
                && cdp_has_settled_youtube_target(port);
            if ready {
                let since = *settled_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_secs(2) {
                    break Ok(cookies);
                }
            } else {
                settled_since = None;
            }
        };

        cdp_close(port);
        for _ in 0..20 {
            if let Ok(Some(_)) = child.try_wait() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let pid = child.id().to_string();
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &pid, "/T", "/F"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
        }
        let _ = child.kill();
        let _ = child.wait();

        result
    }
}

#[cfg(feature = "browser-login")]
pub fn detected_browser_name() -> Option<String> {
    cdp::find_browser().map(|(n, _)| n)
}

#[cfg(feature = "browser-login")]
impl YtClient {
    pub async fn browser_sign_in(
        &self,
        profile_dir: std::path::PathBuf,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<AccountInfo> {
        let (_, exe) = cdp::find_browser().ok_or_else(|| {
            YtError::AuthFailed(
                "No supported browser found. Install Google Chrome, Microsoft Edge, Cốc Cốc, Brave, Vivaldi, Opera, or Chromium, or import cookies instead."
                    .into(),
            )
        })?;
        let proxy_url = self.config().proxy_url;
        let cancel_check = std::sync::Arc::clone(&cancel);
        let cookies = tokio::task::spawn_blocking(move || {
            cdp::run_browser_login_blocking(exe, profile_dir, proxy_url, cancel)
        })
        .await
        .map_err(|e| YtError::AuthFailed(format!("browser sign-in task failed: {e}")))??;

        self.connect_web_cookies_with_cancel(cookies, Some(&cancel_check))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_netscape_cookies_txt_with_httponly() {
        let txt = "\
# Netscape HTTP Cookie File
#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1800000000\tLOGIN_INFO\tabc123
.youtube.com\tTRUE\t/\tTRUE\t1800000000\tSAPISID\tsap_val
youtube.com\tFALSE\t/\tTRUE\t1800000000\tSID\tsid_val
.google.com\tTRUE\t/\tTRUE\t1800000000\tNID\tignored
";
        let c = parse_cookies_txt(txt);
        assert_eq!(c.get("LOGIN_INFO").map(String::as_str), Some("abc123"));
        assert_eq!(c.get("SAPISID").map(String::as_str), Some("sap_val"));
        assert_eq!(c.get("SID").map(String::as_str), Some("sid_val"));
        assert!(!c.contains_key("NID"));
        assert!(has_valid_web_cookies(&c));
    }

    #[test]
    fn parses_cookie_header_with_optional_prefix() {
        let c1 = parse_cookie_header("Cookie: SAPISID=a=b; __Secure-3PAPISID=p3; SID=s1;");
        assert_eq!(c1.get("SAPISID").map(String::as_str), Some("a=b"));
        assert_eq!(c1.get("__Secure-3PAPISID").map(String::as_str), Some("p3"));
        assert_eq!(c1.get("SID").map(String::as_str), Some("s1"));
        assert!(has_valid_web_cookies(&c1));

        let c2 = parse_cookie_header("SAPISID=x; __Secure-3PSID=y");
        assert!(has_valid_web_cookies(&c2));
    }

    #[test]
    fn parses_datasync_id_and_bootstrap_meta() {
        assert_eq!(
            parse_datasync_id("channel_sync||user_sess"),
            (Some("channel_sync".into()), Some("user_sess".into()))
        );
        assert_eq!(
            parse_datasync_id("primary_user||"),
            (None, Some("primary_user".into()))
        );
        assert_eq!(
            parse_datasync_id("single_user"),
            (None, Some("single_user".into()))
        );
        assert_eq!(parse_datasync_id(""), (None, None));

        let html = r#"<script>ytcfg.set({"LOGGED_IN":true,"DATASYNC_ID":"page123||user456","SESSION_INDEX":"2"});</script>"#;
        assert_eq!(
            extract_bootstrap_meta(html),
            (Some("page123".into()), Some("user456".into()), 2)
        );
    }

    #[test]
    fn builds_sapisidhash_classic_and_user_session_variants() {
        let mut cookies = BTreeMap::new();
        cookies.insert("SAPISID".into(), "s0".into());
        cookies.insert("__Secure-1PAPISID".into(), "s1".into());
        cookies.insert("__Secure-3PAPISID".into(), "s3".into());

        let modern = build_sapisidhash_header(
            &cookies,
            "https://music.youtube.com",
            1_700_000_000,
            Some("user_session"),
        )
        .unwrap();
        assert_eq!(
            modern,
            "SAPISIDHASH 1700000000_e62c83785193599f21223e35ba49e8c78967aae2_u \
             SAPISID1PHASH 1700000000_d203afad737b9b14c294fd43d9d5b66da64d72ec_u \
             SAPISID3PHASH 1700000000_992fdea0264fba143edc391950741889005ca09e_u"
        );

        let classic =
            build_sapisidhash_header(&cookies, YOUTUBE_ORIGIN, 1_700_000_000, None).unwrap();
        assert!(classic.contains("SAPISIDHASH 1700000000_"));
        assert!(classic.contains("SAPISID1PHASH 1700000000_"));
        assert!(classic.contains("SAPISID3PHASH 1700000000_"));
        assert!(!classic.contains("_u"));
    }

    #[test]
    fn encodes_create_comment_params_protobuf() {
        let encoded = encode_create_comment_params("dQw4w9WgXcQ");
        assert!(encoded.contains("%3D"));
        let decoded_uri: String =
            url::form_urlencoded::parse(format!("v={encoded}").as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(decoded_uri)
            .unwrap();
        let mut expected = vec![0x12, 0x0b];
        expected.extend_from_slice(b"dQw4w9WgXcQ");
        expected.extend_from_slice(&[0x2a, 0x00, 0x50, 0x07]);
        assert_eq!(bytes, expected);
    }

    #[test]
    fn encodes_live_chat_params_double_base64() {
        let params = encode_live_chat_params("UC123", "vid456");
        let outer = base64::engine::general_purpose::STANDARD
            .decode(&params)
            .unwrap();
        let uri_str = String::from_utf8(outer).unwrap();
        let inner_b64: String =
            url::form_urlencoded::parse(format!("p={uri_str}").as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .unwrap();
        let pb = base64::engine::general_purpose::STANDARD
            .decode(inner_b64)
            .unwrap();
        assert_eq!(
            pb,
            vec![
                0x0a, 0x11, 0x2a, 0x0f, 0x0a, 0x05, b'U', b'C', b'1', b'2', b'3', 0x12, 0x06,
                b'v', b'i', b'd', b'4', b'5', b'6', 0x10, 0x01, 0x18, 0x04
            ]
        );
    }

    #[test]
    fn validates_youtube_https_origins_strictly() {
        assert!(is_youtube_https("https://s.youtube.com/api/stats/playback?x=1"));
        assert!(is_youtube_https("https://www.youtube.com/api/stats/watchtime"));
        assert!(is_youtube_https("https://youtube.com/api/stats/watchtime"));
        assert!(!is_youtube_https("http://s.youtube.com/api"));
        assert!(!is_youtube_https("https://youtube.com.evil.example/api"));
        assert!(!is_youtube_https("https://www.youtube.com@evil.example/api"));
        assert!(!is_youtube_https("https://www.youtube.com:443/api"));
        assert!(!is_youtube_https("https://evilyoutube.com/api"));
        assert!(!is_youtube_https("https://.youtube.com/api"));
    }

    #[test]
    fn parses_home_chips_cloud_and_view_model() {
        let raw = json!({
            "header": {
                "feedFilterChipBarRenderer": {
                    "contents": [
                        {
                            "chipCloudChipRenderer": {
                                "text": { "simpleText": "All" },
                                "isSelected": true,
                                "navigationEndpoint": {
                                    "browseEndpoint": { "params": "p_all" }
                                }
                            }
                        },
                        {
                            "chipCloudChipRenderer": {
                                "text": { "simpleText": "Music" },
                                "isSelected": false,
                                "navigationEndpoint": {
                                    "continuationCommand": { "token": "cont_music" }
                                }
                            }
                        }
                    ]
                },
                "chipBarViewModel": {
                    "chips": [
                        {
                            "chipViewModel": {
                                "text": "Gaming",
                                "selected": false,
                                "tapCommand": {
                                    "innertubeCommand": {
                                        "continuationCommand": { "token": "cont_gaming" }
                                    }
                                }
                            }
                        }
                    ]
                }
            }
        });
        let chips = parse_home_chips(&raw);
        assert_eq!(chips.len(), 3);
        assert_eq!(
            chips[0],
            HomeChip {
                title: "All".into(),
                params: Some("p_all".into()),
                continuation: None,
                selected: true,
            }
        );
        assert_eq!(
            chips[1],
            HomeChip {
                title: "Music".into(),
                params: None,
                continuation: Some("cont_music".into()),
                selected: false,
            }
        );
        assert_eq!(
            chips[2],
            HomeChip {
                title: "Gaming".into(),
                params: None,
                continuation: Some("cont_gaming".into()),
                selected: false,
            }
        );
    }

    #[test]
    fn finds_history_feedback_token_for_non_english_via_delete_icon() {
        let raw = json!({
            "menu": {
                "menuRenderer": {
                    "items": [
                        {
                            "menuServiceItemRenderer": {
                                "text": { "runs": [{ "text": "Thêm vào danh sách chờ" }] },
                                "icon": { "iconType": "ADD_TO_QUEUE" },
                                "serviceEndpoint": {
                                    "feedbackEndpoint": { "feedbackToken": "tok_queue" }
                                }
                            }
                        },
                        {
                            "menuServiceItemRenderer": {
                                "text": { "runs": [{ "text": "Xóa khỏi lịch sử xem" }] },
                                "icon": { "iconType": "DELETE" },
                                "serviceEndpoint": {
                                    "confirmDialogEndpoint": {
                                        "content": {
                                            "confirmDialogRenderer": {
                                                "confirmButton": {
                                                    "buttonRenderer": {
                                                        "command": {
                                                            "feedbackEndpoint": { "feedbackToken": "tok_delete_vi" }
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
        assert_eq!(
            find_history_feedback_token(&raw).as_deref(),
            Some("tok_delete_vi")
        );

        let list_vm = json!({
            "listItemViewModel": {
                "title": { "content": "履歴から削除" },
                "leadingImage": {
                    "sources": [{ "clientResource": { "imageName": "DELETE" } }]
                },
                "rendererContext": {
                    "commandContext": {
                        "onTap": {
                            "innertubeCommand": {
                                "feedbackEndpoint": { "feedbackToken": "tok_delete_ja" }
                            }
                        }
                    }
                }
            }
        });
        assert_eq!(
            find_history_feedback_token(&list_vm).as_deref(),
            Some("tok_delete_ja")
        );
    }

    #[test]
    fn parses_notifications_targets_and_record_click_without_avatar_fallback() {
        let raw = json!({
            "actions": [{
                "openPopupAction": {
                    "popup": {
                        "multiPageMenuRenderer": {
                            "sections": [{
                                "multiPageMenuNotificationSectionRenderer": {
                                    "items": [
                                        {
                                            "notificationRenderer": {
                                                "notificationId": "n1",
                                                "shortMessage": { "simpleText": "New Short" },
                                                "sentTimeText": { "simpleText": "1h ago" },
                                                "thumbnail": { "thumbnails": [{ "url": "https://yt3.ggpht.com/ch.jpg" }] },
                                                "navigationEndpoint": {
                                                    "reelWatchEndpoint": { "videoId": "shortVid123" }
                                                },
                                                "recordClickEndpoint": {
                                                    "recordNotificationInteractionsEndpoint": {
                                                        "serializedRecordNotificationInteractionsRequest": "click_params_1"
                                                    }
                                                },
                                                "read": false
                                            }
                                        },
                                        {
                                            "notificationRenderer": {
                                                "notificationId": "n2",
                                                "shortMessage": { "simpleText": "Channel update" },
                                                "thumbnail": { "thumbnails": [{ "url": "https://yt3.ggpht.com/ch2.jpg" }] },
                                                "videoThumbnail": { "thumbnails": [{ "url": "https://i.ytimg.com/vi/abc/hqdefault.jpg", "width": 480 }] },
                                                "navigationEndpoint": {
                                                    "browseEndpoint": { "browseId": "UCchan123" }
                                                },
                                                "read": true
                                            }
                                        }
                                    ]
                                }
                            }]
                        }
                    }
                }
            }]
        });
        let (items, cont) = parse_notifications_response(&raw);
        assert!(cont.is_none());
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].thumbnail, None);
        assert_eq!(
            items[0].channel_avatar.as_deref(),
            Some("https://yt3.ggpht.com/ch.jpg")
        );
        assert_eq!(items[0].video_id.as_deref(), Some("shortVid123"));
        assert_eq!(
            items[0].target,
            Some(NotificationTarget::Short("shortVid123".into()))
        );
        assert_eq!(
            items[0].record_click_params.as_deref(),
            Some("click_params_1")
        );
        assert!(!items[0].is_read);

        assert_eq!(
            items[1].thumbnail.as_deref(),
            Some("https://i.ytimg.com/vi/abc/hqdefault.jpg")
        );
        assert_eq!(items[1].video_id, None);
        assert_eq!(
            items[1].target,
            Some(NotificationTarget::Channel("UCchan123".into()))
        );
        assert!(items[1].is_read);
    }

    #[test]
    fn check_innertube_error_handles_status_failed() {
        assert!(check_innertube_error(&json!({ "status": "STATUS_SUCCEEDED" })).is_ok());

        let with_alert = json!({
            "status": "STATUS_FAILED",
            "alerts": [{
                "alertRenderer": {
                    "type": "ERROR",
                    "text": { "simpleText": "Playlist is full" }
                }
            }]
        });
        match check_innertube_error(&with_alert) {
            Err(YtError::Api(msg)) => assert_eq!(msg, "Playlist is full"),
            other => panic!("expected YtError::Api, got {other:?}"),
        }

        let bare_failed = json!({ "status": "STATUS_FAILED" });
        match check_innertube_error(&bare_failed) {
            Err(YtError::Api(msg)) => assert!(msg.contains("STATUS_FAILED"), "{msg}"),
            other => panic!("expected YtError::Api, got {other:?}"),
        }
    }

    #[test]
    fn parses_playlist_notification_targets() {
        for (browse_id, expected_list) in [
            ("VLPLabc123", "PLabc123"),
            ("VLWL", "WL"),
            ("PLxyz999", "PLxyz999"),
            ("OLAK5uy_k123", "OLAK5uy_k123"),
            ("RDMMabc", "RDMMabc"),
            ("UUchan123", "UUchan123"),
            ("WL", "WL"),
            ("LL", "LL"),
        ] {
            let ep = json!({ "browseEndpoint": { "browseId": browse_id } });
            assert_eq!(
                parse_notification_target(&ep),
                Some(NotificationTarget::Playlist(expected_list.into())),
                "failed for {browse_id}"
            );
        }
        let ch_ep = json!({ "browseEndpoint": { "browseId": "UCchan123" } });
        assert_eq!(
            parse_notification_target(&ch_ep),
            Some(NotificationTarget::Channel("UCchan123".into()))
        );
    }

    #[test]
    fn parses_playlist_memberships_from_add_to_playlist_response() {
        let raw = json!({
            "contents": [{
                "addToPlaylistRenderer": {
                    "playlists": [
                        {
                            "addToPlaylistOptionRenderer": {
                                "playlistId": "WL",
                                "title": { "simpleText": "Watch later" },
                                "containsSelectedVideos": "ALL"
                            }
                        },
                        {
                            "addToPlaylistOptionRenderer": {
                                "playlistId": "PLabc123",
                                "title": { "runs": [{ "text": "Favorites" }] },
                                "containsSelectedVideos": "NONE",
                                "isSelected": false
                            }
                        },
                        {
                            "addToPlaylistOptionRenderer": {
                                "playlistId": "PLdef456",
                                "title": { "simpleText": "Selected via bool" },
                                "isSelected": true
                            }
                        }
                    ]
                }
            }]
        });
        let memberships = parse_playlist_memberships(&raw);
        assert_eq!(
            memberships,
            vec![
                ("WL".into(), "Watch later".into(), true),
                ("PLabc123".into(), "Favorites".into(), false),
                ("PLdef456".into(), "Selected via bool".into(), true),
            ]
        );
    }

    #[test]
    fn builds_playlist_move_and_meta_actions() {
        assert_eq!(
            build_playlist_move_action("SET_B", Some("SET_A"), None),
            json!({
                "action": "ACTION_MOVE_VIDEO_AFTER",
                "setVideoId": "SET_B",
                "movedSetVideoIdPredecessor": "SET_A"
            })
        );
        assert_eq!(
            build_playlist_move_action("SET_B", None, Some("SET_FIRST")),
            json!({
                "action": "ACTION_MOVE_VIDEO_BEFORE",
                "setVideoId": "SET_B",
                "movedSetVideoIdSuccessor": "SET_FIRST"
            })
        );
        assert_eq!(
            build_playlist_move_action("SET_B", None, None),
            json!({
                "action": "ACTION_MOVE_VIDEO_BEFORE",
                "setVideoId": "SET_B"
            })
        );

        let meta_actions = build_playlist_update_meta_actions(
            Some("Updated description"),
            Some(PlaylistPrivacy::Unlisted),
        );
        assert_eq!(
            meta_actions,
            vec![
                json!({
                    "action": "ACTION_SET_PLAYLIST_DESCRIPTION",
                    "playlistDescription": "Updated description"
                }),
                json!({
                    "action": "ACTION_SET_PLAYLIST_PRIVACY",
                    "playlistPrivacy": "UNLISTED"
                }),
            ]
        );
    }

    #[test]
    fn finds_clear_history_feedback_token_without_matching_video_delete() {
        let raw = json!({
            "contents": {
                "twoColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "itemSectionRenderer": {
                                            "contents": [{
                                                "videoRenderer": {
                                                    "videoId": "vid00000001",
                                                    "menu": {
                                                        "menuRenderer": {
                                                            "items": [{
                                                                "menuServiceItemRenderer": {
                                                                    "icon": { "iconType": "DELETE" },
                                                                    "serviceEndpoint": {
                                                                        "feedbackEndpoint": { "feedbackToken": "video_remove_tok" }
                                                                    }
                                                                }
                                                            }]
                                                        }
                                                    }
                                                }
                                            }]
                                        }
                                    }]
                                }
                            }
                        }
                    }],
                    "secondaryContents": {
                        "browseSecondaryContentsRenderer": {
                            "contents": [{
                                "browseFeedActionsRenderer": {
                                    "contents": [{
                                        "buttonRenderer": {
                                            "text": { "runs": [{ "text": "Clear all watch history" }] },
                                            "icon": { "iconType": "DELETE" },
                                            "navigationEndpoint": {
                                                "confirmDialogEndpoint": {
                                                    "content": {
                                                        "confirmDialogRenderer": {
                                                            "confirmButton": {
                                                                "buttonRenderer": {
                                                                    "serviceEndpoint": {
                                                                        "feedbackEndpoint": { "feedbackToken": "clear_all_tok" }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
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
            find_clear_history_feedback_token(&raw).as_deref(),
            Some("clear_all_tok")
        );
    }

    #[test]
    fn resolves_live_chat_params_prefers_server_params_over_protobuf() {
        assert_eq!(
            resolve_live_chat_params("vid456", Some("UC123"), Some("SERVER_CHAT_PARAMS")).unwrap(),
            "SERVER_CHAT_PARAMS"
        );
        assert_eq!(
            resolve_live_chat_params("vid456", Some("UC123"), None).unwrap(),
            encode_live_chat_params("UC123", "vid456")
        );
        assert_eq!(
            resolve_live_chat_params("vid456", Some("UC123"), Some("   ")).unwrap(),
            encode_live_chat_params("UC123", "vid456")
        );
        assert!(resolve_live_chat_params("vid456", None, None).is_err());
    }

    #[test]
    fn parses_notification_dismiss_token_from_contextual_menu() {
        let raw = json!({
            "actions": [{
                "openPopupAction": {
                    "popup": {
                        "multiPageMenuRenderer": {
                            "sections": [{
                                "multiPageMenuNotificationSectionRenderer": {
                                    "items": [{
                                        "notificationRenderer": {
                                            "notificationId": "n_dismiss_1",
                                            "shortMessage": { "simpleText": "Uploaded" },
                                            "contextualMenu": {
                                                "menuRenderer": {
                                                    "items": [{
                                                        "menuServiceItemRenderer": {
                                                            "text": { "simpleText": "Hide this notification" },
                                                            "icon": { "iconType": "NOTIFICATIONS_OFF" },
                                                            "serviceEndpoint": {
                                                                "feedbackEndpoint": { "feedbackToken": "fb_hide_123" }
                                                            }
                                                        }
                                                    }]
                                                }
                                            }
                                        }
                                    }]
                                }
                            }]
                        }
                    }
                }
            }]
        });
        let (items, _) = parse_notifications_response(&raw);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].dismiss_token.as_deref(), Some("fb_hide_123"));
    }

    #[tokio::test]
    async fn remote_history_search_requires_auth_and_sign_out_marks_dirty() {
        let client = YtClient::new(Default::default()).unwrap();
        assert!(matches!(
            client.remote_history_search("rust").await,
            Err(YtError::AuthRequired(_))
        ));

        client.load_auth_session(AuthSession {
            web: Some(WebCookieSession {
                cookies: BTreeMap::from([
                    ("SAPISID".into(), "s".into()),
                    ("SID".into(), "d".into()),
                ]),
                channel_syncid: Some("brand_page_id".into()),
                ..Default::default()
            }),
            active_page_id: Some("brand_page_id".into()),
            ..Default::default()
        });
        assert!(!client.take_auth_dirty());
        client.sign_out().await.unwrap();
        assert!(client.take_auth_dirty());
        assert!(!client.is_signed_in());
    }

    #[test]
    fn parse_cookies_txt_skips_expired_and_ranks_domains() {
        let future = now_unix() + 3600;
        let expired = 1_500_000_000;
        let txt = format!(
            ".youtube.com\tTRUE\t/\tTRUE\t{expired}\tEXPIRED_TOK\told_val\n\
             .youtube.com\tTRUE\t/\tTRUE\t0\tSESSION_TOK\tsess_val\n\
             .youtube.com\tTRUE\t/\tTRUE\t{future}\tSAPISID\troot_dot\n\
             www.youtube.com\tFALSE\t/\tTRUE\t{future}\tSAPISID\twww_val\n\
             music.youtube.com\tFALSE\t/\tTRUE\t{future}\tSAPISID\tmusic_val\n\
             music.youtube.com\tFALSE\t/\tTRUE\t{future}\tSID\tmusic_sid\n\
             www.youtube.com\tFALSE\t/\tTRUE\t{future}\tSID\twww_sid\n\
             youtube.com\tFALSE\t/\tTRUE\t{future}\tSID\troot_nodot\n\
             music.youtube.com\tFALSE\t/\tTRUE\t{future}\tLOGIN_INFO\tfirst_music\n\
             .www.youtube.com\tTRUE\t/\tTRUE\t{future}\tLOGIN_INFO\tdot_www\n"
        );
        let parsed = parse_cookies_txt(&txt);
        assert!(!parsed.contains_key("EXPIRED_TOK"));
        assert_eq!(parsed.get("SESSION_TOK").map(String::as_str), Some("sess_val"));
        assert_eq!(parsed.get("SAPISID").map(String::as_str), Some("root_dot"));
        assert_eq!(parsed.get("SID").map(String::as_str), Some("root_nodot"));
        assert_eq!(parsed.get("LOGIN_INFO").map(String::as_str), Some("dot_www"));
    }

    #[tokio::test]
    async fn connect_web_cookies_with_cancel_does_not_mutate_when_cancelled() {
        let client = YtClient::new(Default::default()).unwrap();
        let initial = AuthSession {
            tv: Some(TvOAuthTokens {
                access_token: "tv_tok".into(),
                refresh_token: "tv_ref".into(),
                expires_at: now_unix() + 3600,
            }),
            account: Some(AccountInfo {
                name: "Existing User".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        client.load_auth_session(initial.clone());

        let cancel = std::sync::atomic::AtomicBool::new(true);
        let cookies = BTreeMap::from([
            ("SAPISID".into(), "new_sap".into()),
            ("SID".into(), "new_sid".into()),
        ]);
        let res = client
            .connect_web_cookies_with_cancel(cookies, Some(&cancel))
            .await;
        assert!(matches!(res, Err(YtError::AuthFailed(ref m)) if m == "cancelled"));
        assert_eq!(client.auth_session(), initial);
        assert!(!client.take_auth_dirty());
    }

    #[tokio::test]
    async fn poll_tv_device_auth_cancel_and_web_account_preservation() {
        let client = YtClient::new(Default::default()).unwrap();
        let web_acc = AccountInfo {
            name: "Web Rich User".into(),
            handle: Some("@webrich".into()),
            email: Some("web@example.com".into()),
            avatar: Some("https://yt3.ggpht.com/avatar.jpg".into()),
        };
        client.load_auth_session(AuthSession {
            web: Some(WebCookieSession {
                cookies: BTreeMap::from([
                    ("SAPISID".into(), "s".into()),
                    ("SID".into(), "d".into()),
                ]),
                ..Default::default()
            }),
            account: Some(web_acc.clone()),
            ..Default::default()
        });

        let cancel = std::sync::atomic::AtomicBool::new(true);
        let dc = DeviceCode {
            device_code: "dev".into(),
            user_code: "usr".into(),
            verification_url: "https://www.google.com/device".into(),
            interval: 5,
            expires_in: 1800,
        };
        let cancelled = client
            .poll_tv_device_auth_with_cancel(&dc, Some(&cancel))
            .await;
        assert!(matches!(cancelled, Err(YtError::AuthFailed(ref m)) if m == "cancelled"));
        assert!(client.auth_session().tv.is_none());

        let (prev_tv, preserved) = client.apply_tv_tokens_preserving_web_account(TvOAuthTokens {
            access_token: "tv_acc".into(),
            refresh_token: "tv_ref".into(),
            expires_at: now_unix() + 3600,
        });
        assert!(prev_tv.is_none());
        assert_eq!(preserved.as_ref(), Some(&web_acc));
        assert_eq!(client.account_info().as_ref(), Some(&web_acc));
        assert!(client.has_tv_auth());
        assert!(client.has_web_auth());
    }

    #[tokio::test]
    async fn disconnect_web_and_disconnect_tv_preserve_remaining_method() {
        let cfg = crate::config::ClientConfig {
            proxy_url: Some("http://127.0.0.1:9".into()),
            ..Default::default()
        };
        let web_acc = AccountInfo {
            name: "Web User".into(),
            email: Some("user@example.com".into()),
            ..Default::default()
        };
        let make_dual_session = || AuthSession {
            tv: Some(TvOAuthTokens {
                access_token: "tv_acc".into(),
                refresh_token: "tv_ref".into(),
                expires_at: now_unix() + 3600,
            }),
            web: Some(WebCookieSession {
                cookies: BTreeMap::from([
                    ("SAPISID".into(), "s".into()),
                    ("SID".into(), "d".into()),
                ]),
                channel_syncid: Some("page1".into()),
                ..Default::default()
            }),
            account: Some(web_acc.clone()),
            channels: vec![ChannelAccount {
                name: "Web User".into(),
                handle: None,
                avatar: None,
                page_id: Some("page1".into()),
                session_index: 0,
                selected: true,
                subscriber_text: None,
            }],
            active_page_id: Some("page1".into()),
        };

        let c1 = YtClient::new(cfg.clone()).unwrap();
        c1.load_auth_session(make_dual_session());
        assert!(!c1.take_auth_dirty());
        c1.disconnect_web().await.unwrap();
        assert!(c1.take_auth_dirty());
        assert!(!c1.has_web_auth());
        assert!(c1.has_tv_auth());
        let s1 = c1.auth_session();
        assert!(s1.web.is_none());
        assert!(s1.active_page_id.is_none());
        assert!(s1.channels.is_empty());
        assert!(s1.tv.is_some());

        let c2 = YtClient::new(cfg).unwrap();
        c2.load_auth_session(make_dual_session());
        assert!(!c2.take_auth_dirty());
        c2.disconnect_tv().await.unwrap();
        assert!(c2.take_auth_dirty());
        assert!(!c2.has_tv_auth());
        assert!(c2.has_web_auth());
        let s2 = c2.auth_session();
        assert!(s2.tv.is_none());
        assert!(s2.web.is_some());
        assert_eq!(s2.account.as_ref(), Some(&web_acc));
    }

    #[cfg(all(windows, feature = "browser-login"))]
    #[test]
    fn parse_command_exe_path_handles_quoted_and_unquoted_commands() {
        assert_eq!(
            cdp::parse_command_exe_path(
                r#""C:\Program Files\CocCoc\Browser\Application\browser.exe" --single-argument %1"#
            ),
            Some(std::path::PathBuf::from(
                r"C:\Program Files\CocCoc\Browser\Application\browser.exe"
            ))
        );
        assert_eq!(
            cdp::parse_command_exe_path(
                r"C:\Program Files\Google\Chrome\Application\chrome.exe -- %1"
            ),
            Some(std::path::PathBuf::from(
                r"C:\Program Files\Google\Chrome\Application\chrome.exe"
            ))
        );
        assert_eq!(cdp::parse_command_exe_path("   "), None);
    }

    #[cfg(all(windows, feature = "browser-login"))]
    #[test]
    fn identify_chromium_browser_recognizes_coccoc_and_skips_firefox() {
        use std::path::Path;
        assert_eq!(
            cdp::identify_chromium_browser(Path::new(
                r"C:\Program Files\CocCoc\Browser\Application\browser.exe"
            )),
            Some("Cốc Cốc")
        );
        assert_eq!(
            cdp::identify_chromium_browser(Path::new(
                r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
            )),
            Some("Microsoft Edge")
        );
        assert_eq!(
            cdp::identify_chromium_browser(Path::new(
                r"C:\Users\u\AppData\Local\Programs\Opera GX\opera.exe"
            )),
            Some("Opera GX")
        );
        assert_eq!(
            cdp::identify_chromium_browser(Path::new(
                r"C:\Program Files\Mozilla Firefox\firefox.exe"
            )),
            None
        );
    }

    #[cfg(all(windows, feature = "browser-login"))]
    #[test]
    fn detect_browsers_prioritizes_windows_default_chromium_browser() {
        let all = cdp::detect_browsers();
        for (_, p) in &all {
            assert!(p.is_file(), "detected browser path does not exist: {p:?}");
        }
        if let Some(def) = cdp::windows_default_chromium_browser() {
            assert_eq!(cdp::find_browser(), Some(def));
        }
    }

    #[cfg(feature = "browser-login")]
    #[test]
    fn is_blank_or_newtab_url_detects_blank_and_custom_newtabs() {
        assert!(cdp::is_blank_or_newtab_url(""));
        assert!(cdp::is_blank_or_newtab_url("about:blank"));
        assert!(cdp::is_blank_or_newtab_url("coccoc://newtab/"));
        assert!(cdp::is_blank_or_newtab_url("chrome://newtab"));
        assert!(cdp::is_blank_or_newtab_url("edge://newtab/"));
        assert!(cdp::is_blank_or_newtab_url("opera://startpage/"));
        assert!(!cdp::is_blank_or_newtab_url("https://accounts.google.com/v3/signin/identifier"));
        assert!(!cdp::is_blank_or_newtab_url("https://www.youtube.com/"));
    }

    #[test]
    fn signin_url_uses_account_chooser_without_passive_auto_redirect() {
        assert!(GOOGLE_SIGNIN_URL.starts_with("https://accounts.google.com/AccountChooser?"));
        assert!(!GOOGLE_SIGNIN_URL.contains("passive=true"));
    }

    #[test]
    fn notification_target_validates_video_ids_and_playlist_tile_skips_ads() {
        assert_eq!(
            parse_notification_target(&json!({ "watchEndpoint": { "videoId": "short_id" } })),
            None
        );
        assert_eq!(
            parse_notification_target(&json!({ "reelWatchEndpoint": { "videoId": "sb-acq-c-projectemu-wn-NNDc" } })),
            None
        );
        assert_eq!(
            parse_notification_target(&json!({ "watchEndpoint": { "videoId": "dQw4w9WgXcQ" } })),
            Some(NotificationTarget::Video("dQw4w9WgXcQ".into()))
        );

        let ad_tile = json!({
            "contentId": "PL12345",
            "contentType": "TILE_CONTENT_TYPE_PLAYLIST",
            "onSelectCommand": { "ypcGetOffersEndpoint": {} },
            "metadata": { "tileMetadataRenderer": { "title": { "simpleText": "Promo" } } }
        });
        assert!(parse_playlist_tile(&ad_tile).is_none());
    }

    #[test]
    fn parse_guide_and_partition_remote_playlists_work() {
        assert_eq!(normalize_playlist_id(" VLPL123 "), "PL123");
        assert_eq!(normalize_playlist_id("OLAK5uy_abc"), "OLAK5uy_abc");

        let guide = json!({
            "items": [
                {
                    "guideEntryRenderer": {
                        "formattedTitle": { "simpleText": "Watch later" },
                        "navigationEndpoint": { "browseEndpoint": { "browseId": "VLWL" } }
                    }
                },
                {
                    "guideEntryRenderer": {
                        "formattedTitle": { "simpleText": "Liked videos" },
                        "navigationEndpoint": { "browseEndpoint": { "browseId": "VLLL" } }
                    }
                },
                {
                    "guideEntryRenderer": {
                        "formattedTitle": { "simpleText": "Chill Mix" },
                        "navigationEndpoint": { "browseEndpoint": { "browseId": "VLPLChill1" } }
                    }
                }
            ]
        });
        let guide_pls = parse_guide_playlists(&guide);
        assert_eq!(guide_pls.len(), 1);
        assert_eq!(guide_pls[0].id, "PLChill1");
        assert_eq!(guide_pls[0].title, "Chill Mix");

        let browsed = vec![
            PlaylistItem {
                id: "VLPLChill1".into(),
                title: "Chill Mix".into(),
                thumbnail: Some("https://img.example/1.jpg".into()),
                ..Default::default()
            },
            PlaylistItem {
                id: "PLThirdParty".into(),
                title: "Saved Album Mix".into(),
                ..Default::default()
            },
            PlaylistItem {
                id: "WL".into(),
                title: "Watch later".into(),
                ..Default::default()
            },
        ];
        let mems = Some(vec![
            ("WL".to_string(), "Watch later".to_string(), false),
            ("PLChill1".to_string(), "Chill Mix".to_string(), false),
            ("PLNewEmpty".to_string(), "New Empty".to_string(), false),
        ]);
        let snap = partition_remote_playlists(browsed.clone(), mems);
        assert_eq!(snap.owned.len(), 2);
        assert_eq!(snap.owned[0].id, "PLChill1");
        assert_eq!(snap.owned[0].thumbnail.as_deref(), Some("https://img.example/1.jpg"));
        assert_eq!(snap.owned[1].id, "PLNewEmpty");
        assert_eq!(snap.saved.len(), 1);
        assert_eq!(snap.saved[0].id, "PLThirdParty");

        let tv_only_snap = partition_remote_playlists(browsed, None);
        assert_eq!(tv_only_snap.owned.len(), 2);
        assert!(tv_only_snap.saved.is_empty());
    }

    #[tokio::test]
    async fn load_auth_session_and_revoke_session_tokens_isolate_state() {
        let client = YtClient::new(crate::config::ClientConfig {
            proxy_url: Some("http://127.0.0.1:9".into()),
            ..Default::default()
        })
        .unwrap();
        client
            .inner
            .history_removal_tokens
            .lock()
            .insert("vid1".into(), "tok1".into());
        *client.inner.studio_bootstrap.write() = Some((
            Instant::now(),
            crate::studio::StudioWebBootstrap {
                channel_id: "UCold".into(),
                ..Default::default()
            },
        ));
        let gen_before = client.auth_generation();

        let active_session = AuthSession {
            tv: Some(TvOAuthTokens {
                access_token: "active_tv".into(),
                refresh_token: "active_tv_ref".into(),
                expires_at: now_unix() + 3600,
            }),
            ..Default::default()
        };
        let active_studio = crate::studio::StudioOAuthTokens {
            client_id: "cid_active".into(),
            access_token: "active_studio".into(),
            refresh_token: "active_studio_ref".into(),
            expires_at: now_unix() + 3600,
            ..Default::default()
        };
        client.load_auth_session(active_session.clone());
        client.load_studio_oauth(Some(active_studio.clone()));

        assert_eq!(client.auth_generation(), gen_before + 1);
        assert!(client.inner.history_removal_tokens.lock().is_empty());
        assert!(client.inner.studio_bootstrap.read().is_none());
        assert!(!client.take_auth_dirty());

        let old_session = AuthSession {
            tv: Some(TvOAuthTokens {
                access_token: "old_tv".into(),
                refresh_token: "old_tv_ref".into(),
                expires_at: now_unix() + 3600,
            }),
            ..Default::default()
        };
        let old_studio = crate::studio::StudioOAuthTokens {
            client_id: "cid_old".into(),
            access_token: "old_studio".into(),
            refresh_token: "old_studio_ref".into(),
            expires_at: now_unix() + 3600,
            ..Default::default()
        };
        client
            .revoke_session_tokens(&old_session, Some(&old_studio))
            .await;

        assert_eq!(client.auth_session(), active_session);
        assert_eq!(client.studio_oauth(), Some(active_studio));
        assert_eq!(client.auth_generation(), gen_before + 1);
        assert!(!client.take_auth_dirty());
        assert!(!client.take_studio_oauth_dirty());
    }

    #[test]
    fn builds_remove_video_by_id_action() {
        assert_eq!(
            build_remove_video_by_id_action("dQw4w9WgXcQ"),
            json!({
                "action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID",
                "removedVideoId": "dQw4w9WgXcQ"
            })
        );
    }

    #[test]
    fn normalize_playlist_id_strips_optional_vl_prefix() {
        assert_eq!(normalize_playlist_id("VLPLabc123"), "PLabc123");
        assert_eq!(normalize_playlist_id(" VLWL "), "WL");
        assert_eq!(normalize_playlist_id("VLLL"), "LL");
        assert_eq!(normalize_playlist_id("PLabc123"), "PLabc123");
        assert_eq!(normalize_playlist_id("OLAK5uy_abc"), "OLAK5uy_abc");
        assert_eq!(normalize_playlist_id("VL"), "VL");
        assert_eq!(normalize_playlist_id(""), "");
    }

    #[tokio::test]
    async fn playlist_remove_video_by_id_requires_web_auth() {
        let client = YtClient::new(Default::default()).unwrap();
        assert!(matches!(
            client
                .playlist_remove_video_by_id("PL123", "dQw4w9WgXcQ")
                .await,
            Err(YtError::AuthRequired(_))
        ));
    }

    #[test]
    fn sts_cache_seed_and_expiry() {
        let client = YtClient::new(Default::default()).unwrap();
        let now = now_unix().max(0) as u64;
        assert_eq!(client.cached_signature_timestamp(), None);

        client.seed_signature_timestamp(0, now);
        assert_eq!(client.cached_signature_timestamp(), None);

        client.seed_signature_timestamp(20123, now.saturating_sub(STS_CACHE_TTL_SECS));
        assert_eq!(client.cached_signature_timestamp(), None);

        client.seed_signature_timestamp(20123, now.saturating_sub(STS_CACHE_TTL_SECS + 60));
        assert_eq!(client.cached_signature_timestamp(), None);

        client.seed_signature_timestamp(20123, now);
        assert_eq!(client.cached_signature_timestamp(), Some((20123, now)));

        client.seed_signature_timestamp(99999, now.saturating_sub(STS_CACHE_TTL_SECS + 1));
        assert_eq!(client.cached_signature_timestamp(), Some((20123, now)));

        client.bump_network_epoch();
        assert_eq!(client.cached_signature_timestamp(), None);
    }

    #[test]
    fn extract_continuation_finds_supported_tokens() {
        let cmd = json!({
            "onResponseReceivedActions": [{
                "appendContinuationItemsAction": {
                    "continuationItems": [{
                        "continuationItemRenderer": {
                            "continuationEndpoint": {
                                "continuationCommand": { "token": "tok_cmd" }
                            }
                        }
                    }]
                }
            }]
        });
        assert_eq!(extract_continuation(&cmd), Some("tok_cmd".into()));

        let next_data = json!({
            "continuations": [{
                "nextContinuationData": { "continuation": "tok_next" }
            }]
        });
        assert_eq!(extract_continuation(&next_data), Some("tok_next".into()));

        let empty = json!({
            "continuationCommand": { "token": "" },
            "nextContinuationData": { "continuation": "" }
        });
        assert_eq!(extract_continuation(&empty), None);

        let missing = json!({ "items": [{ "id": "abc" }] });
        assert_eq!(extract_continuation(&missing), None);
    }

    #[test]
    fn notifications_skip_ad_and_promo_targets() {
        for promo_id in [
            "SPunlimited",
            "SPunlimited_offer",
            "FEpremium",
            "SPyoutube_premium",
            "FEcommerce",
            "FEstorefront",
        ] {
            assert_eq!(browse_id_to_notification_target(promo_id), None);
            let ep = json!({ "browseEndpoint": { "browseId": promo_id } });
            assert_eq!(parse_notification_target(&ep), None);
        }

        let raw = json!({
            "actions": [{
                "openPopupAction": {
                    "popup": {
                        "multiPageMenuRenderer": {
                            "sections": [{
                                "multiPageMenuNotificationSectionRenderer": {
                                    "items": [
                                        {
                                            "notificationRenderer": {
                                                "notificationId": "promo_1",
                                                "shortMessage": { "simpleText": "Try YouTube Premium" },
                                                "navigationEndpoint": {
                                                    "browseEndpoint": { "browseId": "SPunlimited_trial" }
                                                }
                                            }
                                        },
                                        {
                                            "notificationRenderer": {
                                                "notificationId": "promo_2",
                                                "shortMessage": { "simpleText": "Special offer" },
                                                "navigationEndpoint": {
                                                    "ypcGetOffersEndpoint": { "params": "abc" }
                                                }
                                            }
                                        },
                                        {
                                            "notificationRenderer": {
                                                "notificationId": "ad_1",
                                                "shortMessage": { "simpleText": "Sponsored" },
                                                "promoId": "promo_xyz",
                                                "navigationEndpoint": {
                                                    "watchEndpoint": { "videoId": "dQw4w9WgXcQ" }
                                                }
                                            }
                                        },
                                        {
                                            "notificationRenderer": {
                                                "notificationId": "ok_1",
                                                "shortMessage": { "simpleText": "Real upload" },
                                                "navigationEndpoint": {
                                                    "watchEndpoint": { "videoId": "dQw4w9WgXcQ" }
                                                }
                                            }
                                        }
                                    ]
                                }
                            }]
                        }
                    }
                }
            }]
        });
        let (items, _) = parse_notifications_response(&raw);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "ok_1");
        assert_eq!(
            items[0].target,
            Some(NotificationTarget::Video("dQw4w9WgXcQ".into()))
        );
    }

    #[test]
    fn clear_stale_web_session_clears_page_cache_and_bumps_generation() {
        let client = YtClient::new(Default::default()).unwrap();
        client.load_auth_session(AuthSession {
            web: Some(WebCookieSession {
                cookies: BTreeMap::from([
                    ("SAPISID".into(), "s".into()),
                    ("SID".into(), "d".into()),
                ]),
                ..Default::default()
            }),
            ..Default::default()
        });
        let gen_before = client.auth_generation();
        client.page_cache_put("home".into(), crate::PageCacheValue::Page(Page::default()));
        assert!(client.page_cache_get("home").is_some());

        let next_gen = client.clear_stale_web_session_if_gen(Some(gen_before));
        assert_eq!(next_gen, Some(gen_before + 1));
        assert_eq!(client.auth_generation(), gen_before + 1);
        assert!(client.page_cache_get("home").is_none());
        assert!(!client.has_web_auth());

        assert_eq!(client.clear_stale_web_session_if_gen(Some(gen_before)), None);
    }

    #[test]
    fn auth_expiry_and_tv_revocation_detectors() {
        assert_eq!(json_auth_error_code(&json!({ "error": { "code": 401 } })), Some(401));
        assert_eq!(json_auth_error_code(&json!({ "error": { "code": 403 } })), Some(403));
        assert_eq!(json_auth_error_code(&json!({ "error": { "code": 500 } })), None);
        assert_eq!(json_auth_error_code(&json!({})), None);

        assert!(response_indicates_logged_out(&json!({
            "responseContext": {
                "serviceTrackingParams": [{
                    "service": "GFEEDBACK",
                    "params": [{ "key": "logged_in", "value": "0" }]
                }]
            }
        })));
        assert!(!response_indicates_logged_out(&json!({
            "responseContext": {
                "serviceTrackingParams": [{
                    "service": "GFEEDBACK",
                    "params": [{ "key": "logged_in", "value": "1" }]
                }]
            }
        })));
        assert!(!response_indicates_logged_out(&json!({ "responseContext": {} })));

        for err in ["invalid_grant", "unauthorized_client", "deleted_client", "invalid_client"] {
            assert!(is_tv_oauth_revocation_error(&json!({ "error": err })));
        }
        assert!(!is_tv_oauth_revocation_error(&json!({ "error": "temporarily_unavailable" })));
        assert!(!is_tv_oauth_revocation_error(&Value::Null));
    }

    #[tokio::test]
    async fn tv_refresh_rotates_token_and_preserves_on_transient_400() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let responses = vec![
            (
                200u16,
                r#"{"access_token":"tok_new","expires_in":3600,"refresh_token":"rt_rotated"}"#.to_string(),
            ),
            (
                400u16,
                r#"{"error":"rate_limit_exceeded"}"#.to_string(),
            ),
            (
                400u16,
                r#"{"error":"invalid_grant"}"#.to_string(),
            ),
        ];
        let server = tokio::spawn(async move {
            for (status, body) in responses {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let client = YtClient::new(Default::default()).unwrap();
        let url = format!("http://{addr}/o/oauth2/token");
        assert!(!client.refresh_tv_token_if_expiring_at(300, &url).await.unwrap());

        client.load_auth_session(AuthSession {
            tv: Some(TvOAuthTokens {
                access_token: "tok_old".into(),
                refresh_token: "rt_old".into(),
                expires_at: now_unix() + 1000,
            }),
            ..Default::default()
        });
        assert!(!client.refresh_tv_token_if_expiring_at(300, &url).await.unwrap());

        { client.inner.auth.write().tv.as_mut().unwrap().expires_at = now_unix() + 120; }
        assert!(client.refresh_tv_token_if_expiring_at(300, &url).await.unwrap());
        let tv = client.auth_session().tv.unwrap();
        assert_eq!(tv.access_token, "tok_new");
        assert_eq!(tv.refresh_token, "rt_rotated");

        { client.inner.auth.write().tv.as_mut().unwrap().expires_at = now_unix() - 10; }
        let err = client.refresh_tv_token_if_expiring_at(300, &url).await.unwrap_err();
        assert!(matches!(err, YtError::HttpStatus { status: 400, .. }));
        assert!(client.auth_session().tv.is_some());

        let err = client.refresh_tv_token_if_expiring_at(300, &url).await.unwrap_err();
        assert!(matches!(err, YtError::AuthFailed(_)));
        assert!(client.auth_session().tv.is_none());

        server.await.unwrap();
    }

    #[tokio::test]
    async fn expire_web_session_sets_notice_and_clears_web() {
        let client = YtClient::new(Default::default()).unwrap();
        client.load_auth_session(AuthSession {
            web: Some(WebCookieSession {
                cookies: BTreeMap::from([
                    ("SAPISID".into(), "s".into()),
                    ("SID".into(), "d".into()),
                ]),
                ..Default::default()
            }),
            ..Default::default()
        });
        let gen_before = client.auth_generation();
        assert!(!client.take_session_expired_notice());
        assert!(client.expire_web_session_if_gen(gen_before).await);
        assert!(!client.has_web_auth());
        assert!(client.take_session_expired_notice());
        assert!(!client.take_session_expired_notice());
        assert!(!client.expire_web_session_if_gen(gen_before).await);
    }

    #[tokio::test]
    async fn web_auth_403_verifies_session_before_expiring() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let make_client = || {
            let c = YtClient::new(Default::default()).unwrap();
            c.load_auth_session(AuthSession {
                web: Some(WebCookieSession {
                    cookies: BTreeMap::from([
                        ("SAPISID".into(), "s".into()),
                        ("SID".into(), "d".into()),
                    ]),
                    ..Default::default()
                }),
                ..Default::default()
            });
            c
        };
        let valid_account = r#"{"actions":[{"openPopupAction":{"popup":{"multiPageMenuRenderer":{"header":{"activeAccountHeaderRenderer":{"accountName":{"simpleText":"Alice"}}}}}}}]}"#;
        let json_403 = r#"{"error":{"code":403,"message":"The caller does not have permission","status":"PERMISSION_DENIED"}}"#;
        let json_401 = r#"{"error":{"code":401,"message":"Unauthenticated"}}"#;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let responses = vec![
            (403u16, "Forbidden".to_string()),
            (200u16, valid_account.to_string()),
            (403u16, "Forbidden".to_string()),
            (503u16, "Service Unavailable".to_string()),
            (503u16, "Service Unavailable".to_string()),
            (403u16, "Forbidden".to_string()),
            (401u16, "Unauthorized".to_string()),
            (200u16, json_403.to_string()),
            (200u16, valid_account.to_string()),
            (200u16, json_403.to_string()),
            (401u16, "Unauthorized".to_string()),
            (200u16, json_401.to_string()),
        ];
        let server = tokio::spawn(async move {
            for (status, body) in responses {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let api_base = format!("http://{addr}");
        async fn call_ep(c: &YtClient, base: &str, ep: &str) -> Result<Value> {
            c.call_web_authed_with_client_at(
                base,
                ep,
                json!({}),
                "WEB",
                "1",
                WEB_CLIENT_VERSION,
                crate::config::BROWSER_UA,
            )
            .await
        }

        let c1 = make_client();
        let err1 = call_ep(&c1, &api_base, "like/like").await.unwrap_err();
        assert!(matches!(err1, YtError::HttpStatus { status: 403, .. }));
        assert!(c1.has_web_auth());
        assert!(!c1.take_session_expired_notice());

        let c2 = make_client();
        let err2 = call_ep(&c2, &api_base, "like/like").await.unwrap_err();
        assert!(matches!(err2, YtError::HttpStatus { status: 403, .. }));
        assert!(c2.has_web_auth());
        assert!(!c2.take_session_expired_notice());

        let c3 = make_client();
        let err3 = call_ep(&c3, &api_base, "like/like").await.unwrap_err();
        assert!(matches!(err3, YtError::AuthFailed(_)));
        assert!(!c3.has_web_auth());
        assert!(c3.take_session_expired_notice());

        let c4 = make_client();
        let err4 = call_ep(&c4, &api_base, "like/like").await.unwrap_err();
        assert!(matches!(err4, YtError::Api(ref m) if m == "The caller does not have permission"));
        assert!(c4.has_web_auth());
        assert!(!c4.take_session_expired_notice());

        let c5 = make_client();
        let err5 = call_ep(&c5, &api_base, "like/like").await.unwrap_err();
        assert!(matches!(err5, YtError::AuthFailed(_)));
        assert!(!c5.has_web_auth());
        assert!(c5.take_session_expired_notice());

        let c6 = make_client();
        let err6 = call_ep(&c6, &api_base, "like/like").await.unwrap_err();
        assert!(matches!(err6, YtError::AuthFailed(_)));
        assert!(!c6.has_web_auth());
        assert!(c6.take_session_expired_notice());

        server.await.unwrap();
    }

    #[tokio::test]
    async fn switch_channel_rollback_restores_session_expired_notice() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            sock.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        });

        let client = YtClient::new(Default::default()).unwrap();
        let initial = AuthSession {
            web: Some(WebCookieSession {
                cookies: BTreeMap::from([
                    ("SAPISID".into(), "s".into()),
                    ("SID".into(), "d".into()),
                ]),
                channel_syncid: Some("orig_page".into()),
                session_index: 0,
                ..Default::default()
            }),
            active_page_id: Some("orig_page".into()),
            ..Default::default()
        };
        client.load_auth_session(initial.clone());
        assert!(!client.take_session_expired_notice());

        let err = client
            .switch_channel_at(Some("stale_page".into()), 0, &format!("http://{addr}"))
            .await
            .unwrap_err();
        assert!(matches!(err, YtError::AuthFailed(_)));
        assert_eq!(client.auth_session(), initial);
        assert!(!client.take_session_expired_notice());
        server.await.unwrap();
    }
}
