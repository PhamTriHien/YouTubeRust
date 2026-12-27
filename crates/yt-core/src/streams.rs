use crate::error::{Result, YtError};
use crate::innertube::{INNERTUBE_BASE, WEB_CLIENT_VERSION};
use crate::json::s;
use crate::types::{CaptionTrack, Storyboard, StreamFormat, StreamInfo, StreamSource};
use crate::YtClient;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const STREAM_CACHE_TTL: Duration = Duration::from_secs(20 * 60);
const STREAM_EXCLUDED_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const STREAM_CACHE_MAX_ENTRIES: usize = 32;
const STREAM_EXPIRE_MARGIN_SECS: u64 = 300;
const VISITOR_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const STREAM_CASCADE_DEADLINE: Duration = Duration::from_secs(22);
const STREAM_IPV4_FALLBACK_MIN_BUDGET: Duration = Duration::from_secs(12);

const VISION_VERSION: &str = "1.02";
const VISION_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

const IOS_VERSION: &str = "20.11.6";
const IOS_UA: &str =
    "com.google.ios.youtube/20.11.6 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)";

const IOS_PRODUCER_VERSION: &str = "0.147.945";
pub const IOS_PRODUCER_UA: &str =
    "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)";

const ANDROID_VERSION: &str = "20.10.38";
pub const ANDROID_UA: &str = "com.google.android.youtube/20.10.38 (Linux; U; Android 11) gzip";

pub const ANDROID_VR_UA: &str = "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip";
const VR_VERSION: &str = "1.65.10";
const VR_UA: &str = ANDROID_VR_UA;

pub const WEB_SAFARI_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.5 Safari/605.1.15,gzip(gfe)";
pub const MWEB_UA: &str = "Mozilla/5.0 (iPad; CPU OS 16_7_10 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.6 Mobile/15E148 Safari/604.1,gzip(gfe)";

impl StreamSource {
    pub fn user_agent(self) -> &'static str {
        match self {
            StreamSource::VisionOs => VISION_UA,
            StreamSource::Ios => IOS_UA,
            StreamSource::IosProducer => IOS_PRODUCER_UA,
            StreamSource::Android => ANDROID_UA,
            StreamSource::AndroidVr => ANDROID_VR_UA,
            StreamSource::TvHtml5 => crate::auth::TV_UA,
            StreamSource::WebSafari => WEB_SAFARI_UA,
            StreamSource::Mweb => MWEB_UA,
            StreamSource::WebAuthed => crate::config::BROWSER_UA,
        }
    }
}

pub fn stream_user_agent(url: &str) -> &'static str {
    if url.contains("c=ANDROID_VR") || url.contains("/c/ANDROID_VR") {
        ANDROID_VR_UA
    } else if url.contains("c=ANDROID") || url.contains("/c/ANDROID") {
        ANDROID_UA
    } else if url.contains("c=IOS_PRODUCER") || url.contains("/c/IOS_PRODUCER") {
        IOS_PRODUCER_UA
    } else if url.contains("c=VISIONOS") || url.contains("/c/VISIONOS") {
        VISION_UA
    } else if url.contains("c=TVHTML5") || url.contains("/c/TVHTML5") {
        crate::auth::TV_UA
    } else if url.contains("c=MWEB") || url.contains("/c/MWEB") {
        MWEB_UA
    } else if url.contains("c=IOS") || url.contains("/c/IOS") {
        IOS_UA
    } else {
        crate::BROWSER_UA
    }
}

#[derive(Clone, Debug)]
pub struct FormatPreferences {
    pub max_height: u32,
    pub codec_pref: String,
    pub audio_lang: Option<String>,
    pub enhanced_bitrate: bool,
    pub original_audio: bool,
    pub ui_language: String,
}

impl Default for FormatPreferences {
    fn default() -> Self {
        Self {
            max_height: 1080,
            codec_pref: "vp9".into(),
            audio_lang: None,
            enhanced_bitrate: false,
            original_audio: true,
            ui_language: "en".into(),
        }
    }
}

struct HlsClientSpec {
    label: &'static str,
    source: StreamSource,
    id: &'static str,
    version: &'static str,
    ua: &'static str,
    client_fields: Value,
    use_cached_visitor: bool,
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn extract_url_expire(raw_url: &str) -> Option<u64> {
    let parsed = url::Url::parse(raw_url).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k == "expire"
            && let Ok(ts) = v.trim().parse::<u64>()
        {
            return Some(ts);
        }
    }
    let mut segments = parsed.path_segments()?;
    while let Some(seg) = segments.next() {
        if seg == "expire"
            && let Some(val) = segments.next()
            && let Ok(ts) = val.trim().parse::<u64>()
        {
            return Some(ts);
        }
    }
    None
}

pub(crate) fn compute_earliest_expire(info: &StreamInfo) -> Option<u64> {
    let mut earliest: Option<u64> = None;
    let mut consider = |raw_url: &str| {
        if raw_url.is_empty() {
            return;
        }
        if let Some(exp) = extract_url_expire(raw_url) {
            earliest = Some(earliest.map_or(exp, |cur| cur.min(exp)));
        }
    };
    if let Some(hls) = info.hls_url.as_deref() {
        consider(hls);
    }
    for fmt in info
        .audio
        .iter()
        .chain(info.video.iter())
        .chain(info.muxed.iter())
    {
        consider(&fmt.url);
    }
    earliest
}

fn earliest_expire_is_expired(earliest_expire: Option<u64>, now_unix: u64) -> bool {
    earliest_expire.is_some_and(|exp| exp <= now_unix.saturating_add(STREAM_EXPIRE_MARGIN_SECS))
}

#[cfg(test)]
fn stream_is_expired(info: &StreamInfo, now_unix: u64) -> bool {
    earliest_expire_is_expired(compute_earliest_expire(info), now_unix)
}

impl YtClient {
    pub fn invalidate_stream(&self, video_id: &str) {
        self.inner.stream_cache.lock().remove(video_id);
        self.clear_visitor_cache();
        self.inner.ios_visitor.lock().clear();
    }

    pub fn clear_stream_cache(&self) {
        let mut cache = self.inner.stream_cache.lock();
        cache.clear();
        cache.shrink_to(16);
    }

    fn cache_get_stream(&self, video_id: &str) -> Option<StreamInfo> {
        let now_unix = current_unix_secs();
        let cache = self.inner.stream_cache.lock();
        cache
            .get(video_id)
            .filter(|entry| {
                entry.inserted_at.elapsed() < entry.ttl
                    && !earliest_expire_is_expired(entry.earliest_expire, now_unix)
            })
            .map(|entry| entry.info.clone())
    }

    #[cfg(test)]
    fn cache_put_stream(&self, video_id: &str, info: &StreamInfo) {
        self.cache_put_stream_with_ttl(video_id, info, STREAM_CACHE_TTL);
    }

    fn cache_put_stream_with_ttl(&self, video_id: &str, info: &StreamInfo, ttl: Duration) {
        if info.is_live {
            return;
        }
        let earliest_expire = compute_earliest_expire(info);
        let now_unix = current_unix_secs();
        let mut cache = self.inner.stream_cache.lock();
        cache.retain(|_, entry| {
            entry.inserted_at.elapsed() < entry.ttl
                && !earliest_expire_is_expired(entry.earliest_expire, now_unix)
        });
        if cache.len() >= STREAM_CACHE_MAX_ENTRIES
            && !cache.contains_key(video_id)
            && let Some(oldest_key) = cache
                .iter()
                .min_by_key(|(_, entry)| entry.inserted_at)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest_key);
        }
        let mut cached_info = info.clone();
        cached_info.hls_master_manifest = None;
        cache.insert(
            video_id.to_string(),
            crate::CachedStreamEntry {
                info: cached_info,
                inserted_at: Instant::now(),
                ttl,
                earliest_expire,
            },
        );
    }

    fn inflight_lock(&self, video_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.inner.inflight_streams.lock();
        if map.len() > 200 {
            map.retain(|_, v| Arc::strong_count(v) > 1);
        }
        map.entry(video_id.to_string()).or_default().clone()
    }

    pub(crate) fn clear_visitor_cache(&self) {
        *self.inner.visitor_cache.lock() = None;
    }

    pub async fn visitor_data(&self) -> Option<String> {
        let epoch = self.network_epoch();
        let auth_gen = self.auth_generation();
        {
            let guard = self.inner.visitor_cache.lock();
            if let Some((val, ts, cached_epoch)) = guard.as_ref()
                && *cached_epoch == epoch
                && ts.elapsed() < VISITOR_CACHE_TTL
            {
                return Some(val.clone());
            }
        }
        let cfg = self.config();
        let mut client = json!({
            "clientName": "WEB",
            "clientVersion": WEB_CLIENT_VERSION,
            "hl": cfg.language,
        });
        if let Some(gl) = crate::config::effective_gl(&cfg.region) {
            client["gl"] = json!(gl);
        }
        let body = json!({
            "context": {
                "client": client
            }
        });
        for attempt in 0..2 {
            let resp = match self
                .http_client()
                .post(format!("{INNERTUBE_BASE}/visitor_id?prettyPrint=false"))
                .json(&body)
                .send()
                .await
            {
                Ok(r) => r,
                Err(_) if attempt == 0 => {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
                Err(_) => return None,
            };
            let status = resp.status().as_u16();
            if !resp.status().is_success() {
                if attempt == 0 && (status >= 500 || status == 429 || status == 408) {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
                return None;
            }
            let v: Value = match resp.json().await {
                Ok(v) => v,
                Err(_) if attempt == 0 => {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
                Err(_) => return None,
            };
            let visitor = v
                .pointer("/responseContext/visitorData")
                .and_then(Value::as_str)?
                .to_string();
            if self.network_epoch() == epoch && self.auth_generation() == auth_gen {
                *self.inner.visitor_cache.lock() = Some((visitor.clone(), Instant::now(), epoch));
            }
            return Some(visitor);
        }
        None
    }

    pub async fn get_streams(&self, video_id: &str) -> Result<StreamInfo> {
        self.get_streams_excluding(video_id, &[]).await
    }

    pub async fn get_streams_excluding(
        &self,
        video_id: &str,
        excluded: &[StreamSource],
    ) -> Result<StreamInfo> {
        if !crate::json::is_valid_video_id(video_id) {
            return Err(YtError::StreamUnavailable {
                video_id: video_id.to_string(),
                details: "This video is unavailable".to_string(),
            });
        }
        if excluded.is_empty()
            && let Some(cached) = self.cache_get_stream(video_id)
        {
            return Ok(cached);
        }
        let lock = self.inflight_lock(video_id);
        let _guard = lock.lock().await;
        if excluded.is_empty()
            && let Some(cached) = self.cache_get_stream(video_id)
        {
            return Ok(cached);
        }
        let info = self.resolve_streams_cascade_inner(video_id, excluded).await?;
        let ttl = if excluded.is_empty() {
            STREAM_CACHE_TTL
        } else {
            STREAM_EXCLUDED_CACHE_TTL
        };
        self.cache_put_stream_with_ttl(video_id, &info, ttl);
        Ok(info)
    }

    async fn resolve_streams_cascade_inner(
        &self,
        video_id: &str,
        excluded: &[StreamSource],
    ) -> Result<StreamInfo> {
        let can_ipv4_fallback = !self.config().ipv4_only
            && !self.prefer_ipv4_api()
            && self.has_ipv4_api_client();
        let deadline = Instant::now() + STREAM_CASCADE_DEADLINE;

        let mut outcome = match self
            .resolve_streams_cascade_pass(video_id, excluded, 0, deadline, can_ipv4_fallback)
            .await
        {
            Ok(info) => return Ok(info),
            Err(outcome) => outcome,
        };

        if outcome.ipv6_stream_failed && can_ipv4_fallback {
            tracing::info!(
                video_id,
                "IPv6 stream fetch/probe failed; switching API requests to IPv4 for fallback pass"
            );
            self.set_prefer_ipv4_api(true);
            self.inner.ios_visitor.lock().clear();
            self.clear_visitor_cache();

            let fallback_deadline =
                deadline.max(Instant::now() + STREAM_IPV4_FALLBACK_MIN_BUDGET);
            match self
                .resolve_streams_cascade_pass(video_id, excluded, 0, fallback_deadline, false)
                .await
            {
                Ok(info) => return Ok(info),
                Err(v4_outcome) => {
                    let v4_only_transport = !v4_outcome.raw_errs.is_empty()
                        && v4_outcome
                            .raw_errs
                            .iter()
                            .all(is_transport_or_timeout_error);
                    outcome.debug_errs.extend(v4_outcome.debug_errs);
                    outcome.raw_errs.extend(v4_outcome.raw_errs);

                    if v4_only_transport {
                        self.set_prefer_ipv4_api(false);
                        self.inner.ios_visitor.lock().clear();
                        self.clear_visitor_cache();
                        if outcome.next_unauthed_idx < 5
                            && let Some(rem) = deadline.checked_duration_since(Instant::now())
                            && !rem.is_zero()
                        {
                            match self
                                .resolve_streams_cascade_pass(
                                    video_id,
                                    excluded,
                                    outcome.next_unauthed_idx,
                                    deadline,
                                    false,
                                )
                                .await
                            {
                                Ok(info) => return Ok(info),
                                Err(rest) => {
                                    outcome.debug_errs.extend(rest.debug_errs);
                                    outcome.raw_errs.extend(rest.raw_errs);
                                }
                            }
                        }
                    }
                }
            }
        }

        let user_msg = select_user_stream_error(&outcome.raw_errs);
        tracing::warn!(
            video_id,
            clients = %outcome.debug_errs.join(" | "),
            user_msg = %user_msg,
            "stream resolution failed"
        );
        Err(YtError::StreamUnavailable {
            video_id: video_id.to_string(),
            details: user_msg,
        })
    }

    async fn resolve_streams_cascade_pass(
        &self,
        video_id: &str,
        excluded: &[StreamSource],
        start_unauthed_idx: usize,
        deadline: Instant,
        stop_on_ipv6_stream_err: bool,
    ) -> std::result::Result<StreamInfo, CascadePassOutcome> {
        const UNAUTHED_CLIENTS: [(StreamSource, &str); 5] = [
            (StreamSource::VisionOs, "visionOS"),
            (StreamSource::Ios, "iOS"),
            (StreamSource::IosProducer, "iOSProducer"),
            (StreamSource::Android, "Android"),
            (StreamSource::AndroidVr, "AndroidVR"),
        ];

        let mut debug_errs = Vec::new();
        let mut raw_errs = Vec::new();
        let mut consecutive_transport_errs: u8 = 0;
        let mut ipv6_stream_failed = false;
        let mut aborted_by_transport = false;
        let mut deadline_exceeded = false;
        let mut skip_authed = false;
        let mut next_unauthed_idx = UNAUTHED_CLIENTS.len();

        let saw_ipv6_api_peer = std::sync::atomic::AtomicBool::new(false);
        let mut consecutive_ipv6_playability: u8 = 0;

        for (idx, &(source, label)) in UNAUTHED_CLIENTS
            .iter()
            .enumerate()
            .skip(start_unauthed_idx)
        {
            if excluded.contains(&source) {
                continue;
            }
            let Some(remaining) = deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
            else {
                deadline_exceeded = true;
                debug_errs.push(format!("{label}: cascade deadline exceeded"));
                raw_errs.push(YtError::Timeout);
                break;
            };

            let res = tokio::time::timeout(remaining, async {
                let info = match source {
                    StreamSource::VisionOs => {
                        self.visionos_streams_tracked(video_id, Some(&saw_ipv6_api_peer))
                            .await?
                    }
                    StreamSource::Ios => {
                        self.ios_streams_tracked(video_id, Some(&saw_ipv6_api_peer))
                            .await?
                    }
                    StreamSource::IosProducer => {
                        self.ios_producer_streams_tracked(video_id, Some(&saw_ipv6_api_peer))
                            .await?
                    }
                    StreamSource::Android => {
                        self.android_streams_tracked(video_id, Some(&saw_ipv6_api_peer))
                            .await?
                    }
                    StreamSource::AndroidVr => {
                        self.android_vr_streams_tracked(video_id, Some(&saw_ipv6_api_peer))
                            .await?
                    }
                    _ => unreachable!(),
                };
                if !info.video.is_empty() || !info.muxed.is_empty() || info.hls_url.is_some() {
                    Ok(info)
                } else {
                    Err(YtError::Playability {
                        client: label,
                        reason: "no playable HLS or direct formats in response".into(),
                    })
                }
            })
            .await;

            match res {
                Ok(Ok(info)) => return Ok(info),
                Err(_) => {
                    deadline_exceeded = true;
                    debug_errs.push(format!("{label}: cascade deadline exceeded"));
                    raw_errs.push(YtError::Timeout);
                    break;
                }
                Ok(Err(e)) => {
                    let ipv6_err = is_ipv6_stream_error(&e);
                    if ipv6_err {
                        ipv6_stream_failed = true;
                    }
                    if is_transport_or_timeout_error(&e) {
                        consecutive_transport_errs = consecutive_transport_errs.saturating_add(1);
                    } else {
                        consecutive_transport_errs = 0;
                    }
                    let live_offline = is_live_stream_offline_error(&e);
                    let terminal = is_terminal_playability_error(&e);
                    let non_terminal_playability_on_v6 = matches!(e, YtError::Playability { .. })
                        && !terminal
                        && saw_ipv6_api_peer.load(std::sync::atomic::Ordering::Relaxed);
                    if non_terminal_playability_on_v6 {
                        consecutive_ipv6_playability =
                            consecutive_ipv6_playability.saturating_add(1);
                    } else {
                        consecutive_ipv6_playability = 0;
                    }
                    debug_errs.push(format!("{label}: {e}"));
                    raw_errs.push(e);
                    if (ipv6_err || consecutive_ipv6_playability >= 2) && stop_on_ipv6_stream_err {
                        ipv6_stream_failed = true;
                        next_unauthed_idx = idx + 1;
                        break;
                    }
                    if consecutive_transport_errs >= 2 {
                        aborted_by_transport = true;
                        break;
                    }
                    if live_offline {
                        skip_authed = true;
                        break;
                    }
                    if terminal {
                        break;
                    }
                }
            }
        }

        if (self.has_tv_auth() || self.has_web_auth())
            && !skip_authed
            && !deadline_exceeded
            && !aborted_by_transport
            && !(ipv6_stream_failed && stop_on_ipv6_stream_err)
        {
            match self
                .authed_player_streams_inner(
                    video_id,
                    excluded,
                    Some(deadline),
                    consecutive_transport_errs,
                    stop_on_ipv6_stream_err,
                )
                .await
            {
                Ok(info) => return Ok(info),
                Err(errs) => {
                    for (label, e) in errs {
                        if is_ipv6_stream_error(&e) {
                            ipv6_stream_failed = true;
                        }
                        debug_errs.push(format!("{label}: {e}"));
                        raw_errs.push(e);
                    }
                }
            }
        }

        if !ipv6_stream_failed
            && stop_on_ipv6_stream_err
            && saw_ipv6_api_peer.load(std::sync::atomic::Ordering::Relaxed)
            && !raw_errs.is_empty()
            && !raw_errs.iter().any(is_terminal_playability_error)
        {
            ipv6_stream_failed = true;
        }

        Err(CascadePassOutcome {
            debug_errs,
            raw_errs,
            ipv6_stream_failed,
            next_unauthed_idx,
        })
    }

    async fn visionos_streams_tracked(
        &self,
        video_id: &str,
        ipv6_peer: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<StreamInfo> {
        self.hls_client(
            video_id,
            HlsClientSpec {
                label: "visionOS",
                source: StreamSource::VisionOs,
                id: "101",
                version: VISION_VERSION,
                ua: VISION_UA,
                client_fields: json!({
                    "clientName": "VISIONOS",
                    "clientVersion": VISION_VERSION,
                    "deviceMake": "Apple",
                    "deviceModel": "RealityDevice17,1",
                    "osName": "visionOS",
                    "osVersion": "26.5.23O471",
                }),
                use_cached_visitor: true,
            },
            ipv6_peer,
        )
        .await
    }

    async fn ios_streams_tracked(
        &self,
        video_id: &str,
        ipv6_peer: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<StreamInfo> {
        self.hls_client(
            video_id,
            HlsClientSpec {
                label: "iOS",
                source: StreamSource::Ios,
                id: "5",
                version: IOS_VERSION,
                ua: IOS_UA,
                client_fields: json!({
                    "clientName": "IOS",
                    "clientVersion": IOS_VERSION,
                    "deviceMake": "Apple",
                    "deviceModel": "iPhone16,2",
                    "osName": "iPhone",
                    "osVersion": "18.3.2.22D82",
                }),
                use_cached_visitor: false,
            },
            ipv6_peer,
        )
        .await
    }

    async fn ios_producer_streams_tracked(
        &self,
        video_id: &str,
        ipv6_peer: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<StreamInfo> {
        self.hls_client(
            video_id,
            HlsClientSpec {
                label: "iOSProducer",
                source: StreamSource::IosProducer,
                id: "92",
                version: IOS_PRODUCER_VERSION,
                ua: IOS_PRODUCER_UA,
                client_fields: json!({
                    "clientName": "IOS_PRODUCER",
                    "clientVersion": IOS_PRODUCER_VERSION,
                    "deviceMake": "Apple",
                    "deviceModel": "iPhone16,2",
                    "osName": "iPhone",
                    "osVersion": "18.3.2.22D82",
                }),
                use_cached_visitor: true,
            },
            ipv6_peer,
        )
        .await
    }

    async fn send_head_ip_matched(
        &self,
        url: &str,
        ua: &str,
        timeout: Option<Duration>,
    ) -> Result<reqwest::Response> {
        let clients = self.stream_http_clients();
        let (client, pinned) = clients.client_for_url(url);
        let send = |c: &reqwest::Client, req_timeout: Option<Duration>| {
            let mut req = c.head(url).header("User-Agent", ua);
            if let Some(t) = req_timeout {
                req = req.timeout(t);
            }
            req.send()
        };
        let attempt_timeout = if pinned {
            timeout.map(|t| t.min(Duration::from_secs(6)))
        } else {
            timeout
        };
        match send(&client, attempt_timeout).await {
            Ok(resp) => Ok(resp),
            Err(_) if pinned => Ok(send(&clients.default_client(), timeout).await?),
            Err(err) => Err(err.into()),
        }
    }

    async fn probe_hls_segment_url(&self, url: &str, ua: &str) -> Result<()> {
        if !should_probe_url(url) {
            return Ok(());
        }
        let resp = self
            .send_head_ip_matched(url, ua, Some(Duration::from_secs(8)))
            .await?;
        let status = resp.status().as_u16();
        if status == 405 || status == 501 {
            return self.probe_stream_url(url, ua).await;
        }
        if status < 400 || status == 416 {
            return Ok(());
        }
        Err(YtError::HttpStatus {
            status,
            url: url.to_string(),
            body: String::new(),
        })
    }

    async fn probe_hls_variants(
        &self,
        resolved_master_url: &str,
        video: &[StreamFormat],
        ua: &str,
    ) -> Result<()> {
        let master_base = url::Url::parse(resolved_master_url).ok();
        let resolve_variant = |raw: &str| -> String {
            let trimmed = raw.trim();
            if let Some(base) = master_base.as_ref()
                && let Ok(joined) = base.join(trimmed)
            {
                return joined.into();
            }
            trimmed.to_string()
        };
        let preferred = video
            .iter()
            .find(|v| fmt_class(v) <= 1080 && !is_hdr_codecs(&v.codecs) && should_probe_url(&resolve_variant(&v.url)))
            .or_else(|| video.iter().find(|v| should_probe_url(&resolve_variant(&v.url))));
        let Some(fmt) = preferred else {
            return Ok(());
        };
        let variant_url = resolve_variant(&fmt.url);
        let resp = self
            .send_get_ip_matched(&variant_url, ua, None, Some(Duration::from_secs(8)))
            .await?;
        let status = resp.status().as_u16();
        let sub_resolved = resp.url().to_string();
        let sub_text = resp.text().await?;
        if status >= 400 {
            return Err(YtError::HttpStatus {
                status,
                url: variant_url,
                body: sub_text.chars().take(200).collect(),
            });
        }
        if let Some(seg_url) = extract_first_hls_segment_uri(&sub_text, &sub_resolved) {
            self.probe_hls_segment_url(&seg_url, ua).await?;
        }
        Ok(())
    }

    async fn send_get_ip_matched(
        &self,
        url: &str,
        ua: &str,
        range: Option<&str>,
        timeout: Option<Duration>,
    ) -> Result<reqwest::Response> {
        let clients = self.stream_http_clients();
        let (client, pinned) = clients.client_for_url(url);
        let send = |c: &reqwest::Client, req_timeout: Option<Duration>| {
            let mut req = c.get(url).header("User-Agent", ua);
            if let Some(r) = range {
                req = req.header("Range", r);
            }
            if let Some(t) = req_timeout {
                req = req.timeout(t);
            }
            req.send()
        };
        let attempt_timeout = if pinned {
            timeout.map(|t| t.min(Duration::from_secs(6)))
        } else {
            timeout
        };
        match send(&client, attempt_timeout).await {
            Ok(resp) => Ok(resp),
            Err(_) if pinned => Ok(send(&clients.default_client(), timeout).await?),
            Err(err) => Err(err.into()),
        }
    }

    async fn probe_stream_url(&self, url: &str, ua: &str) -> Result<()> {
        self.probe_stream_url_with_len(url, ua, None).await
    }

    async fn probe_stream_url_with_len(
        &self,
        url: &str,
        ua: &str,
        content_length: Option<u64>,
    ) -> Result<()> {
        if !should_probe_url(url) {
            return Ok(());
        }
        const MIDPOINT_PROBE_MIN_BYTES: u64 = 2 * 1024 * 1024;
        const MIDPOINT_PROBE_MAX_OFFSET: u64 = 50_000_000;

        let check_range = |offset: u64| async move {
            let range = format!("bytes={offset}-{offset}");
            let resp = self
                .send_get_ip_matched(url, ua, Some(&range), Some(Duration::from_secs(10)))
                .await?;
            let status = resp.status().as_u16();
            if status < 400 || status == 416 {
                let total = resp
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.rsplit('/').next())
                    .and_then(|s| s.trim().parse::<u64>().ok());
                return Ok(total);
            }
            Err(YtError::HttpStatus {
                status,
                url: url.to_string(),
                body: String::new(),
            })
        };

        // YouTube GVS lets initial header bytes (bytes=0-0) return 206 even when
        // PO-token enforcement rejects playback with HTTP 403 past the init segment.
        if let Some(cl) = content_length
            && cl >= MIDPOINT_PROBE_MIN_BYTES
        {
            let mid = (cl / 2).min(MIDPOINT_PROBE_MAX_OFFSET).min(cl - 1);
            check_range(mid).await?;
            return Ok(());
        }

        let detected_total = check_range(0).await?;
        if content_length.is_none()
            && let Some(total) = detected_total
            && total >= MIDPOINT_PROBE_MIN_BYTES
        {
            let mid = (total / 2).min(MIDPOINT_PROBE_MAX_OFFSET).min(total - 1);
            check_range(mid).await?;
        }
        Ok(())
    }

    async fn probe_audio_formats(&self, info: &mut StreamInfo, ua: &str) -> Result<()> {
        if info.audio.is_empty() {
            return Ok(());
        }
        let first_url = info.audio[0].url.clone();
        let first_len = info.audio[0].content_length;
        match self.probe_stream_url_with_len(&first_url, ua, first_len).await {
            Ok(()) => Ok(()),
            Err(first_err) => {
                if is_format_specific_probe_error(&first_err) && info.audio.len() > 1 {
                    let first_mime = info.audio[0].mime.clone();
                    let first_codec = audio_codec_family(&info.audio[0].codecs);
                    let mut candidates: Vec<usize> = Vec::with_capacity(3);
                    let push_candidate = |list: &mut Vec<usize>, idx: usize| {
                        if list.len() < 3
                            && idx > 0
                            && idx < info.audio.len()
                            && !list.contains(&idx)
                            && info.audio[idx].url != first_url
                            && !list.iter().any(|&c| info.audio[c].url == info.audio[idx].url)
                        {
                            list.push(idx);
                        }
                    };

                    if let Some(diff_idx) = info
                        .audio
                        .iter()
                        .enumerate()
                        .skip(1)
                        .find(|(_, f)| f.mime != first_mime && f.url != first_url)
                        .or_else(|| {
                            info.audio.iter().enumerate().skip(1).find(|(_, f)| {
                                let fam = audio_codec_family(&f.codecs);
                                (!fam.is_empty() || !first_codec.is_empty())
                                    && fam != first_codec
                                    && f.url != first_url
                            })
                        })
                        .map(|(i, _)| i)
                    {
                        push_candidate(&mut candidates, diff_idx);
                    }

                    if let Some(mid_idx) = info
                        .audio
                        .iter()
                        .enumerate()
                        .skip(1)
                        .filter(|(i, f)| {
                            !candidates.contains(i)
                                && f.url != first_url
                                && !candidates.iter().any(|&c| info.audio[c].url == f.url)
                                && f.bitrate > 0
                                && f.bitrate <= 160_000
                        })
                        .min_by_key(|(_, f)| {
                            let fam = audio_codec_family(&f.codecs);
                            let standard_rank = u8::from(!matches!(fam.as_str(), "aac" | "opus" | ""));
                            (standard_rank, f.bitrate.abs_diff(128_000))
                        })
                        .map(|(i, _)| i)
                    {
                        push_candidate(&mut candidates, mid_idx);
                    }

                    push_candidate(&mut candidates, info.audio.len() - 1);

                    let mut failed_urls: Vec<String> = vec![first_url];
                    let mut failed_families: Vec<(String, String, u64)> =
                        vec![(first_mime, first_codec, info.audio[0].bitrate)];
                    for idx in candidates {
                        let url = info.audio[idx].url.clone();
                        let cl = info.audio[idx].content_length;
                        if self.probe_stream_url_with_len(&url, ua, cl).await.is_ok() {
                            let ok_mime = info.audio[idx].mime.clone();
                            let ok_codec = audio_codec_family(&info.audio[idx].codecs);
                            let ok_bitrate = info.audio[idx].bitrate;
                            info.audio.retain(|f| {
                                if failed_urls.iter().any(|u| u == &f.url) {
                                    return false;
                                }
                                let f_codec = audio_codec_family(&f.codecs);
                                for (fm, fc, f_br) in &failed_families {
                                    if f.mime == *fm && f_codec == *fc {
                                        if *fm != ok_mime || *fc != ok_codec {
                                            return false;
                                        }
                                        if (ok_bitrate > 0 && f.bitrate > ok_bitrate)
                                            || (ok_bitrate == 0 && *f_br > 0 && f.bitrate >= *f_br)
                                        {
                                            return false;
                                        }
                                    }
                                }
                                true
                            });
                            return Ok(());
                        }
                        failed_urls.push(url);
                        failed_families.push((
                            info.audio[idx].mime.clone(),
                            audio_codec_family(&info.audio[idx].codecs),
                            info.audio[idx].bitrate,
                        ));
                    }
                }
                Err(first_err)
            }
        }
    }

    async fn probe_stream_info(&self, info: &mut StreamInfo, ua: &str) -> Result<()> {
        if !info.video.is_empty() {
            let first_url = info.video[0].url.clone();
            let first_len = info.video[0].content_length;
            let video_err = match self.probe_stream_url_with_len(&first_url, ua, first_len).await {
                Ok(()) => None,
                Err(first_err) => {
                    let mut recovered = false;
                    if is_format_specific_probe_error(&first_err) && info.video.len() > 1 {
                        let first_class = fmt_class(&info.video[0]);
                        let first_codec = video_codec_family(&info.video[0].codecs);
                        let first_mime = info.video[0].mime.clone();
                        let mut candidates: Vec<usize> = Vec::with_capacity(7);
                        let push_candidate = |list: &mut Vec<usize>, idx: usize| {
                            if idx > 0
                                && idx < info.video.len()
                                && !list.contains(&idx)
                                && info.video[idx].url != first_url
                                && !list.iter().any(|&c| info.video[c].url == info.video[idx].url)
                            {
                                list.push(idx);
                            }
                        };

                        if first_class > 0 {
                            let mut seen_same_class_codecs: Vec<(String, String)> =
                                vec![(first_codec.clone(), first_mime.clone())];
                            for (idx, f) in info.video.iter().enumerate().skip(1) {
                                if seen_same_class_codecs.len() >= 3 {
                                    break;
                                }
                                if fmt_class(f) != first_class || f.url == first_url {
                                    continue;
                                }
                                let fam = video_codec_family(&f.codecs);
                                let key = (fam, f.mime.clone());
                                let is_distinct = if !key.0.is_empty() || !first_codec.is_empty() {
                                    !seen_same_class_codecs.iter().any(|(c, _)| c == &key.0)
                                } else {
                                    !seen_same_class_codecs.iter().any(|(_, m)| m == &key.1)
                                };
                                if is_distinct {
                                    seen_same_class_codecs.push(key);
                                    push_candidate(&mut candidates, idx);
                                }
                            }
                        }

                        let mut has_lower_class = false;
                        for step_cap in [2160u32, 1440, 1080] {
                            if first_class > step_cap
                                && let Some(idx) = info
                                    .video
                                    .iter()
                                    .enumerate()
                                    .skip(1)
                                    .find(|(_, f)| {
                                        let fc = fmt_class(f);
                                        fc > 0 && fc <= step_cap
                                    })
                                    .map(|(i, _)| i)
                            {
                                push_candidate(&mut candidates, idx);
                                has_lower_class = true;
                                if step_cap == 1080 {
                                    let c1080_class = fmt_class(&info.video[idx]);
                                    let c1080 = video_codec_family(&info.video[idx].codecs);
                                    if !first_codec.is_empty()
                                        && c1080 == first_codec
                                        && let Some(alt_idx) = info
                                            .video
                                            .iter()
                                            .enumerate()
                                            .skip(1)
                                            .find(|(_, f)| {
                                                fmt_class(f) == c1080_class
                                                    && video_codec_family(&f.codecs) != first_codec
                                            })
                                            .map(|(i, _)| i)
                                    {
                                        push_candidate(&mut candidates, alt_idx);
                                    }
                                }
                            }
                        }
                        if first_class > 720
                            && let Some(idx) = info
                                .video
                                .iter()
                                .enumerate()
                                .skip(1)
                                .find(|(_, f)| {
                                    let fc = fmt_class(f);
                                    fc > 0 && fc <= 720
                                })
                                .map(|(i, _)| i)
                        {
                            push_candidate(&mut candidates, idx);
                            has_lower_class = true;
                        }
                        if !has_lower_class
                            && first_class > 0
                            && let Some(idx) = info
                                .video
                                .iter()
                                .enumerate()
                                .skip(1)
                                .find(|(_, f)| fmt_class(f) < first_class)
                                .map(|(i, _)| i)
                        {
                            push_candidate(&mut candidates, idx);
                        }
                        push_candidate(&mut candidates, info.video.len() - 1);

                        let mut failed_probes: Vec<(String, u32, String, String)> = vec![(
                            first_url,
                            first_class,
                            first_codec,
                            first_mime,
                        )];
                        for idx in candidates {
                            let url = info.video[idx].url.clone();
                            let cl = info.video[idx].content_length;
                            if self.probe_stream_url_with_len(&url, ua, cl).await.is_ok() {
                                let ok_class = fmt_class(&info.video[idx]);
                                let ok_codec = video_codec_family(&info.video[idx].codecs);
                                let ok_mime = info.video[idx].mime.clone();
                                info.video.retain(|f| {
                                    if failed_probes.iter().any(|(u, _, _, _)| u == &f.url) {
                                        return false;
                                    }
                                    let f_class = fmt_class(f);
                                    if ok_class > 0 && f_class > ok_class {
                                        return false;
                                    }
                                    let f_codec = video_codec_family(&f.codecs);
                                    for (_, fh, fc, fm) in &failed_probes {
                                        if *fh == ok_class {
                                            if !fc.is_empty() && *fc != ok_codec {
                                                if f_codec == *fc {
                                                    return false;
                                                }
                                            } else if fc.is_empty()
                                                && !fm.is_empty()
                                                && *fm != ok_mime
                                                && f.mime == *fm
                                            {
                                                return false;
                                            }
                                        }
                                    }
                                    true
                                });
                                recovered = true;
                                break;
                            }
                            failed_probes.push((
                                url,
                                fmt_class(&info.video[idx]),
                                video_codec_family(&info.video[idx].codecs),
                                info.video[idx].mime.clone(),
                            ));
                        }
                    }
                    if recovered { None } else { Some(first_err) }
                }
            };

            if let Some(first_err) = video_err {
                if is_format_specific_probe_error(&first_err) && !info.muxed.is_empty() {
                    let muxed_url = info.muxed[0].url.clone();
                    let muxed_len = info.muxed[0].content_length;
                    if self
                        .probe_stream_url_with_len(&muxed_url, ua, muxed_len)
                        .await
                        .is_ok()
                    {
                        info.video.clear();
                        info.audio.clear();
                        return Ok(());
                    }
                }
                return Err(first_err);
            }

            if let Err(audio_err) = self.probe_audio_formats(info, ua).await {
                if is_format_specific_probe_error(&audio_err) && !info.muxed.is_empty() {
                    let muxed_url = info.muxed[0].url.clone();
                    let muxed_len = info.muxed[0].content_length;
                    if self
                        .probe_stream_url_with_len(&muxed_url, ua, muxed_len)
                        .await
                        .is_ok()
                    {
                        info.video.clear();
                        info.audio.clear();
                        return Ok(());
                    }
                }
                return Err(audio_err);
            }
            return Ok(());
        }
        if let Some(fmt) = info.muxed.first() {
            let url = fmt.url.clone();
            let cl = fmt.content_length;
            self.probe_stream_url_with_len(&url, ua, cl).await?;
        } else if !info.audio.is_empty() {
            self.probe_audio_formats(info, ua).await?;
        }
        Ok(())
    }

    async fn hls_client(
        &self,
        video_id: &str,
        spec: HlsClientSpec,
        ipv6_peer: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<StreamInfo> {
        let cfg = self.config();
        let http = self.http_client();
        let url = format!("{INNERTUBE_BASE}/player?prettyPrint=false");
        let po_token = self
            .inner
            .po_provider
            .mint_token(video_id)
            .await
            .map(|tok| tok.to_websafe_base64());

        let call = |vd: String| {
            let mut client = spec.client_fields.clone();
            client["userAgent"] = json!(spec.ua);
            client["hl"] = json!(cfg.language);
            if let Some(gl) = crate::config::effective_gl(&cfg.region) {
                client["gl"] = json!(gl);
            }
            if !vd.is_empty() {
                client["visitorData"] = json!(vd);
            }
            let body = build_player_payload(video_id, Some(client), po_token.as_deref(), None);
            let mut req = http
                .post(&url)
                .header("User-Agent", spec.ua)
                .header("X-YouTube-Client-Name", spec.id)
                .header("X-YouTube-Client-Version", spec.version)
                .header("Origin", "https://www.youtube.com");
            if !vd.is_empty() {
                req = req.header("X-Goog-Visitor-Id", &vd);
            }
            let url_ref = url.clone();
            let label = spec.label;
            async move {
                let resp = req.json(&body).send().await?;
                if let Some(flag) = ipv6_peer
                    && resp.remote_addr().is_some_and(|a| a.is_ipv6())
                {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                let status_code = resp.status().as_u16();
                let txt = resp.text().await?;
                if status_code >= 400 {
                    return Err(YtError::HttpStatus {
                        status: status_code,
                        url: url_ref,
                        body: txt.chars().take(300).collect(),
                    });
                }
                let r: Value = serde_json::from_str(&txt)?;
                check_playability(&r, label)?;
                Ok(r)
            }
        };

        let mut used_cached_visitor = false;
        let mut r = if spec.use_cached_visitor {
            let vd = self.visitor_data().await.unwrap_or_default();
            used_cached_visitor = !vd.is_empty();
            match call(vd.clone()).await {
                Ok(resp) => resp,
                Err(err @ YtError::Playability { .. }) if !is_terminal_playability_error(&err) => {
                    if !vd.is_empty() {
                        self.clear_visitor_cache();
                    }
                    used_cached_visitor = false;
                    if let Some(vd2) = self.visitor_data().await
                        && !vd2.is_empty()
                        && vd2 != vd
                    {
                        call(vd2).await?
                    } else {
                        return Err(err);
                    }
                }
                Err(err) => return Err(err),
            }
        } else {
            let mut last_ok: Option<Value> = None;
            let mut last_err: Option<YtError> = None;
            for attempt in 0..2 {
                let kept = self.inner.ios_visitor.lock().clone();
                let vd = match attempt {
                    0 if !kept.is_empty() => kept.clone(),
                    0 => self.visitor_data().await.unwrap_or_default(),
                    _ => String::new(),
                };
                match call(vd.clone()).await {
                    Ok(resp) => {
                        let has_hls = resp.pointer("/streamingData/hlsManifestUrl").is_some();
                        let has_playable_direct = !has_hls && {
                            let preview = parse_player(&resp);
                            !preview.muxed.is_empty() || !preview.video.is_empty()
                        };
                        if has_hls || has_playable_direct {
                            if vd.is_empty()
                                && let Some(v) = resp
                                    .pointer("/responseContext/visitorData")
                                    .and_then(Value::as_str)
                            {
                                *self.inner.ios_visitor.lock() = v.to_string();
                            }
                            last_ok = Some(resp);
                            break;
                        }
                        if !kept.is_empty() && vd == kept {
                            self.inner.ios_visitor.lock().clear();
                        }
                        last_ok = Some(resp);
                    }
                    Err(e) => {
                        if !kept.is_empty() && vd == kept {
                            self.inner.ios_visitor.lock().clear();
                        }
                        let stop = is_terminal_playability_error(&e)
                            || matches!(e, YtError::Http(_) | YtError::Timeout);
                        last_err = Some(e);
                        if stop {
                            break;
                        }
                    }
                }
            }
            match last_ok {
                Some(resp) => resp,
                None => {
                    return Err(last_err.unwrap_or_else(|| {
                        YtError::UnexpectedResponse("iOS player returned empty".into())
                    }));
                }
            }
        };

        let mut info = parse_player(&r);
        if let Some(hls) = info.hls_url.clone() {
            let mut hls_res = self.fetch_hls_variants(&hls, spec.ua).await;
            if matches!(
                hls_res,
                Err(YtError::HttpStatus {
                    status: 403 | 410,
                    ..
                })
            ) && used_cached_visitor
            {
                self.clear_visitor_cache();
                if let Some(vd2) = self.visitor_data().await
                    && !vd2.is_empty()
                    && let Ok(fresh_r) = call(vd2).await
                {
                    r = fresh_r;
                    info = parse_player(&r);
                    if let Some(fresh_hls) = info.hls_url.clone() {
                        hls_res = self.fetch_hls_variants(&fresh_hls, spec.ua).await;
                    }
                }
            }
            let hls_err = match hls_res {
                Ok((resolved_url, text, video, audio)) if !video.is_empty() => {
                    info.audio.clear();
                    info.muxed.clear();
                    info.video = video;
                    info.audio = audio;
                    info.hls_only = true;
                    info.hls_master_manifest = Some((resolved_url, text));
                    info.source = spec.source;
                    return Ok(info);
                }
                Ok(_) => YtError::Playability {
                    client: spec.label,
                    reason: "no playable HLS or direct formats in response".into(),
                },
                Err(e) => e,
            };
            if !info.video.is_empty() || !info.muxed.is_empty() {
                info.hls_url = None;
                match self.probe_stream_info(&mut info, spec.ua).await {
                    Ok(()) => {
                        info.hls_only = false;
                        info.source = spec.source;
                        return Ok(info);
                    }
                    Err(probe_err) => {
                        let hls_is_concrete = matches!(
                            &hls_err,
                            YtError::Http(_) | YtError::Timeout | YtError::HttpStatus { .. }
                        );
                        if !hls_is_concrete {
                            return Err(probe_err);
                        }
                    }
                }
            }
            return Err(hls_err);
        }
        if !info.muxed.is_empty() || !info.video.is_empty() {
            self.probe_stream_info(&mut info, spec.ua).await?;
            info.hls_only = false;
            info.source = spec.source;
            return Ok(info);
        }
        Err(YtError::Playability {
            client: spec.label,
            reason: "no playable HLS or direct formats in response".into(),
        })
    }

    async fn fetch_hls_variants(
        &self,
        master_url: &str,
        ua: &str,
    ) -> Result<(String, String, Vec<StreamFormat>, Vec<StreamFormat>)> {
        for attempt in 0..2 {
            match self
                .send_get_ip_matched(master_url, ua, None, Some(Duration::from_secs(12)))
                .await
            {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let resolved_url = resp.url().to_string();
                    let text = match resp.text().await {
                        Ok(t) => t,
                        Err(_) if attempt == 0 => {
                            tokio::time::sleep(Duration::from_millis(300)).await;
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    };
                    if status >= 400 {
                        let retryable =
                            status == 408 || status == 429 || (500..=599).contains(&status);
                        if retryable && attempt == 0 {
                            tokio::time::sleep(Duration::from_millis(300)).await;
                            continue;
                        }
                        return Err(YtError::HttpStatus {
                            status,
                            url: master_url.to_string(),
                            body: text.chars().take(200).collect(),
                        });
                    }
                    let (video, audio) = parse_hls_master(&text);
                    if !video.is_empty() {
                        self.probe_hls_variants(&resolved_url, &video, ua).await?;
                    }
                    return Ok((resolved_url, text, video, audio));
                }
                Err(e) => {
                    let timed_out = matches!(&e, YtError::Http(re) if re.is_timeout());
                    if attempt == 0 && !timed_out {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        Err(YtError::UnexpectedResponse(
            "HLS playlist fetch exhausted retries".into(),
        ))
    }

    async fn android_streams_tracked(
        &self,
        video_id: &str,
        ipv6_peer: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<StreamInfo> {
        let cfg = self.config();
        let http = self.http_client();
        let url = format!("{INNERTUBE_BASE}/player?prettyPrint=false");
        let po_token = self
            .inner
            .po_provider
            .mint_token(video_id)
            .await
            .map(|tok| tok.to_websafe_base64());

        let call = |vd: String| {
            let mut client = json!({
                "clientName": "ANDROID",
                "clientVersion": ANDROID_VERSION,
                "androidSdkVersion": 30,
                "osName": "Android",
                "osVersion": "11",
                "hl": cfg.language,
            });
            if !vd.is_empty() {
                client["visitorData"] = json!(vd);
            }
            if let Some(gl) = crate::config::effective_gl(&cfg.region) {
                client["gl"] = json!(gl);
            }
            let body = build_player_payload(video_id, Some(client), po_token.as_deref(), None);
            let mut req = http
                .post(&url)
                .header("User-Agent", ANDROID_UA)
                .header("X-YouTube-Client-Name", "3")
                .header("X-YouTube-Client-Version", ANDROID_VERSION);
            if !vd.is_empty() {
                req = req.header("X-Goog-Visitor-Id", &vd);
            }
            let url_ref = url.clone();
            async move {
                let resp = req.json(&body).send().await?;
                if let Some(flag) = ipv6_peer
                    && resp.remote_addr().is_some_and(|a| a.is_ipv6())
                {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                let status_code = resp.status().as_u16();
                let txt = resp.text().await?;
                if status_code >= 400 {
                    return Err(YtError::HttpStatus {
                        status: status_code,
                        url: url_ref,
                        body: txt.chars().take(300).collect(),
                    });
                }
                let r: Value = serde_json::from_str(&txt)?;
                check_playability(&r, "Android")?;
                Ok(r)
            }
        };

        let vd = self.visitor_data().await.unwrap_or_default();
        let r = match call(vd.clone()).await {
            Ok(resp) => resp,
            Err(err @ YtError::Playability { .. }) if !is_terminal_playability_error(&err) => {
                if !vd.is_empty() {
                    self.clear_visitor_cache();
                }
                if let Some(vd2) = self.visitor_data().await
                    && !vd2.is_empty()
                    && vd2 != vd
                {
                    call(vd2).await?
                } else {
                    return Err(err);
                }
            }
            Err(err) => return Err(err),
        };
        let mut info = parse_player(&r);
        if info.video.is_empty()
            && info.muxed.is_empty()
            && let Some(hls) = info.hls_url.clone()
        {
            let (resolved_url, text, video, audio) =
                self.fetch_hls_variants(&hls, ANDROID_UA).await?;
            if !video.is_empty() {
                info.audio = audio;
                info.muxed.clear();
                info.video = video;
                info.hls_only = true;
                info.hls_master_manifest = Some((resolved_url, text));
            }
        }
        if !info.hls_only && (!info.video.is_empty() || !info.muxed.is_empty()) {
            self.probe_stream_info(&mut info, ANDROID_UA).await?;
        }
        info.source = StreamSource::Android;
        Ok(info)
    }

    pub async fn android_vr_streams(&self, video_id: &str) -> Result<StreamInfo> {
        self.android_vr_streams_tracked(video_id, None).await
    }

    async fn android_vr_streams_tracked(
        &self,
        video_id: &str,
        ipv6_peer: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<StreamInfo> {
        let cfg = self.config();
        let http = self.http_client();
        let url = format!("{INNERTUBE_BASE}/player?prettyPrint=false");
        let po_token = self
            .inner
            .po_provider
            .mint_token(video_id)
            .await
            .map(|tok| tok.to_websafe_base64());

        let call = |vd: String| {
            let mut client = json!({
                "clientName": "ANDROID_VR",
                "clientVersion": VR_VERSION,
                "deviceMake": "Oculus",
                "deviceModel": "Quest 3",
                "androidSdkVersion": 32,
                "osName": "Android",
                "osVersion": "12L",
                "hl": cfg.language,
            });
            if !vd.is_empty() {
                client["visitorData"] = json!(vd);
            }
            if let Some(gl) = crate::config::effective_gl(&cfg.region) {
                client["gl"] = json!(gl);
            }
            let body = build_player_payload(video_id, Some(client), po_token.as_deref(), None);
            let mut req = http
                .post(&url)
                .header("User-Agent", VR_UA)
                .header("X-YouTube-Client-Name", "28")
                .header("X-YouTube-Client-Version", VR_VERSION);
            if !vd.is_empty() {
                req = req.header("X-Goog-Visitor-Id", &vd);
            }
            let url_ref = url.clone();
            async move {
                let resp = req.json(&body).send().await?;
                if let Some(flag) = ipv6_peer
                    && resp.remote_addr().is_some_and(|a| a.is_ipv6())
                {
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                let status_code = resp.status().as_u16();
                let txt = resp.text().await?;
                if status_code >= 400 {
                    return Err(YtError::HttpStatus {
                        status: status_code,
                        url: url_ref,
                        body: txt.chars().take(300).collect(),
                    });
                }
                let r: Value = serde_json::from_str(&txt)?;
                check_playability(&r, "AndroidVR")?;
                Ok(r)
            }
        };

        let vd = self.visitor_data().await.unwrap_or_default();
        let r = match call(vd.clone()).await {
            Ok(resp) => resp,
            Err(err @ YtError::Playability { .. }) if !is_terminal_playability_error(&err) => {
                if !vd.is_empty() {
                    self.clear_visitor_cache();
                }
                if let Some(vd2) = self.visitor_data().await
                    && !vd2.is_empty()
                    && vd2 != vd
                {
                    call(vd2).await?
                } else {
                    return Err(err);
                }
            }
            Err(err) => return Err(err),
        };
        let mut info = parse_player(&r);
        if info.video.is_empty()
            && info.muxed.is_empty()
            && let Some(hls) = info.hls_url.clone()
        {
            let (resolved_url, text, video, audio) = self.fetch_hls_variants(&hls, VR_UA).await?;
            if !video.is_empty() {
                info.audio = audio;
                info.muxed.clear();
                info.video = video;
                info.hls_only = true;
                info.hls_master_manifest = Some((resolved_url, text));
            }
        }
        if !info.hls_only && (!info.video.is_empty() || !info.muxed.is_empty()) {
            self.probe_stream_info(&mut info, VR_UA).await?;
        }
        info.source = StreamSource::AndroidVr;
        Ok(info)
    }

    pub async fn authed_player_streams(&self, video_id: &str) -> Result<StreamInfo> {
        let deadline = Some(Instant::now() + STREAM_CASCADE_DEADLINE);
        match self
            .authed_player_streams_inner(video_id, &[], deadline, 0, false)
            .await
        {
            Ok(info) => Ok(info),
            Err(errs) => {
                let debug_errs: Vec<String> = errs
                    .iter()
                    .map(|(label, e)| format!("{label}: {e}"))
                    .collect();
                let raw_errs: Vec<YtError> = errs.into_iter().map(|(_, e)| e).collect();
                let user_msg = select_user_stream_error(&raw_errs);
                tracing::warn!(
                    video_id,
                    clients = %debug_errs.join(" | "),
                    user_msg = %user_msg,
                    "authed stream fallback failed"
                );
                Err(YtError::StreamUnavailable {
                    video_id: video_id.to_string(),
                    details: user_msg,
                })
            }
        }
    }

    async fn authed_player_streams_inner(
        &self,
        video_id: &str,
        excluded: &[StreamSource],
        deadline: Option<Instant>,
        mut consecutive_transport_errs: u8,
        stop_on_ipv6_stream_err: bool,
    ) -> std::result::Result<StreamInfo, Vec<(&'static str, YtError)>> {
        if !self.has_tv_auth() && !self.has_web_auth() {
            return Err(vec![(
                "Authed",
                YtError::AuthRequired(
                    "sign-in required for authenticated stream fallback".into(),
                ),
            )]);
        }

        let remaining_budget = |dl: Option<Instant>| -> Option<Duration> {
            dl.map(|d| d.saturating_duration_since(Instant::now()))
        };

        let po_token = self
            .inner
            .po_provider
            .mint_token(video_id)
            .await
            .map(|tok| tok.to_websafe_base64());
        let sts = match remaining_budget(deadline) {
            Some(rem) if rem.is_zero() => {
                return Err(vec![("Authed", YtError::Timeout)]);
            }
            Some(rem) => tokio::time::timeout(rem, self.signature_timestamp())
                .await
                .ok()
                .flatten(),
            None => self.signature_timestamp().await,
        };
        let mut errs = Vec::new();

        if self.has_tv_auth() && !excluded.contains(&StreamSource::TvHtml5) {
            let fut = async {
                let body = build_player_payload(video_id, None, po_token.as_deref(), sts);
                let r = self.call_tv("player", body).await?;
                let mut info = self
                    .finalize_authed_player(
                        &r,
                        "TVHTML5",
                        StreamSource::TvHtml5,
                        crate::auth::TV_UA,
                    )
                    .await?;
                if !info.hls_only {
                    self.probe_stream_info(&mut info, crate::auth::TV_UA).await?;
                }
                Ok::<StreamInfo, YtError>(info)
            };
            let res = match remaining_budget(deadline) {
                Some(rem) if rem.is_zero() => Err(YtError::Timeout),
                Some(rem) => match tokio::time::timeout(rem, fut).await {
                    Ok(inner) => inner,
                    Err(_) => Err(YtError::Timeout),
                },
                None => fut.await,
            };
            match res {
                Ok(info) => return Ok(info),
                Err(e) => {
                    let ipv6_err = is_ipv6_stream_error(&e);
                    let timed_out = matches!(e, YtError::Timeout);
                    let live_offline = is_live_stream_offline_error(&e);
                    if is_transport_or_timeout_error(&e) {
                        consecutive_transport_errs = consecutive_transport_errs.saturating_add(1);
                    } else {
                        consecutive_transport_errs = 0;
                    }
                    errs.push(("TVHTML5", e));
                    if live_offline
                        || timed_out
                        || consecutive_transport_errs >= 2
                        || (ipv6_err && stop_on_ipv6_stream_err)
                    {
                        return Err(errs);
                    }
                }
            }
        }

        if self.has_web_auth() {
            let web_specs: [(
                &'static str,
                StreamSource,
                &'static str,
                &'static str,
                &'static str,
            ); 3] = [
                (
                    "WEB_SAFARI",
                    StreamSource::WebSafari,
                    "WEB",
                    "1",
                    WEB_SAFARI_UA,
                ),
                ("MWEB", StreamSource::Mweb, "MWEB", "2", MWEB_UA),
                (
                    "WEB",
                    StreamSource::WebAuthed,
                    "WEB",
                    "1",
                    crate::config::BROWSER_UA,
                ),
            ];
            for (label, source, client_name, client_id, ua) in web_specs {
                if excluded.contains(&source) {
                    continue;
                }
                let fut = async {
                    let body = build_player_payload(video_id, None, po_token.as_deref(), sts);
                    let r = if source == StreamSource::WebAuthed {
                        self.call_web_authed("player", body).await?
                    } else {
                        self.call_web_authed_with_client(
                            "player",
                            body,
                            client_name,
                            client_id,
                            WEB_CLIENT_VERSION,
                            ua,
                        )
                        .await?
                    };
                    let mut info = self.finalize_authed_player(&r, label, source, ua).await?;
                    if !info.hls_only {
                        self.probe_stream_info(&mut info, ua).await?;
                    }
                    Ok::<StreamInfo, YtError>(info)
                };
                let res = match remaining_budget(deadline) {
                    Some(rem) if rem.is_zero() => Err(YtError::Timeout),
                    Some(rem) => match tokio::time::timeout(rem, fut).await {
                        Ok(inner) => inner,
                        Err(_) => Err(YtError::Timeout),
                    },
                    None => fut.await,
                };
                match res {
                    Ok(info) => return Ok(info),
                    Err(e) => {
                        let ipv6_err = is_ipv6_stream_error(&e);
                        let timed_out = matches!(e, YtError::Timeout);
                        let live_offline = is_live_stream_offline_error(&e);
                        if is_transport_or_timeout_error(&e) {
                            consecutive_transport_errs =
                                consecutive_transport_errs.saturating_add(1);
                        } else {
                            consecutive_transport_errs = 0;
                        }
                        errs.push((label, e));
                        if live_offline
                            || timed_out
                            || consecutive_transport_errs >= 2
                            || (ipv6_err && stop_on_ipv6_stream_err)
                        {
                            break;
                        }
                    }
                }
            }
        }

        Err(errs)
    }

    async fn finalize_authed_player(
        &self,
        r: &Value,
        client: &'static str,
        source: StreamSource,
        ua: &str,
    ) -> Result<StreamInfo> {
        check_playability(r, client)?;
        let mut info = parse_player(r);
        if info.video.is_empty()
            && info.muxed.is_empty()
            && let Some(hls) = info.hls_url.clone()
        {
            let (resolved_url, text, video, audio) = self.fetch_hls_variants(&hls, ua).await?;
            info.video = video;
            info.audio = audio;
            info.hls_only = true;
            info.hls_master_manifest = Some((resolved_url, text));
        }
        if !info.video.is_empty() || !info.muxed.is_empty() || info.hls_url.is_some() {
            info.source = source;
            return Ok(info);
        }
        Err(YtError::Playability {
            client,
            reason: "no playable HLS or direct formats in response".into(),
        })
    }
}

fn should_probe_url(raw_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host.ends_with("googlevideo.com") || host == "127.0.0.1"
}

fn extract_first_hls_segment_uri(playlist: &str, base_url: &str) -> Option<String> {
    let base = url::Url::parse(base_url).ok();
    let resolve = |raw: &str| -> String {
        let trimmed = raw.trim();
        if let Some(b) = base.as_ref()
            && let Ok(joined) = b.join(trimmed)
        {
            return joined.into();
        }
        trimmed.to_string()
    };
    let mut map_fallback: Option<String> = None;
    for raw_line in playlist.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if !line.starts_with('#') {
            return Some(resolve(line));
        }
        if map_fallback.is_none()
            && line.starts_with("#EXT-X-MAP:")
            && let Some(pos) = line.find("URI=\"")
        {
            let rest = &line[pos + 5..];
            if let Some(end) = rest.find('"') {
                let uri = rest[..end].trim();
                if !uri.is_empty() {
                    map_fallback = Some(resolve(uri));
                }
            }
        }
    }
    map_fallback
}

struct CascadePassOutcome {
    debug_errs: Vec<String>,
    raw_errs: Vec<YtError>,
    ipv6_stream_failed: bool,
    next_unauthed_idx: usize,
}

fn is_ipv6_stream_error(err: &YtError) -> bool {
    match err {
        YtError::HttpStatus { status, url, .. } => {
            (*status == 403 || *status == 408 || (500..=599).contains(status))
                && crate::config::extract_url_ip_family(url) == Some(crate::config::IpFamily::V6)
        }
        YtError::Http(e) => {
            e.url()
                .and_then(|u| crate::config::extract_url_ip_family(u.as_str()))
                == Some(crate::config::IpFamily::V6)
        }
        _ => false,
    }
}

fn is_transport_or_timeout_error(err: &YtError) -> bool {
    match err {
        YtError::Http(_) | YtError::Timeout => true,
        YtError::HttpStatus { status, .. } => *status == 408,
        _ => false,
    }
}

fn is_format_specific_probe_error(err: &YtError) -> bool {
    matches!(
        err,
        YtError::HttpStatus { status, .. } if matches!(*status, 403 | 404 | 410)
    )
}

fn video_codec_family(codecs: &str) -> String {
    let c = codecs.trim().to_ascii_lowercase();
    if c.contains("av01") {
        "av1".to_string()
    } else if c.contains("vp9") || c.contains("vp09") {
        "vp9".to_string()
    } else if c.contains("hvc1")
        || c.contains("hev1")
        || c.contains("dvh1")
        || c.contains("dvhe")
    {
        "hevc".to_string()
    } else if c.contains("avc1") || c.contains("avc3") {
        "h264".to_string()
    } else {
        c.split(',')
            .next()
            .unwrap_or("")
            .trim()
            .split('.')
            .next()
            .unwrap_or("")
            .trim()
            .to_string()
    }
}

fn audio_codec_family(codecs: &str) -> String {
    let c = codecs.trim().to_ascii_lowercase();
    if c.contains("opus") {
        "opus".to_string()
    } else if c.contains("mp4a") {
        "aac".to_string()
    } else {
        c.split(',')
            .next()
            .unwrap_or("")
            .trim()
            .split('.')
            .next()
            .unwrap_or("")
            .trim()
            .to_string()
    }
}

const LIVE_STREAM_OFFLINE_PREFIX: &str = "LIVE_STREAM_OFFLINE:";

fn is_live_stream_offline_error(err: &YtError) -> bool {
    let YtError::Playability { reason, .. } = err else {
        return false;
    };
    let trimmed = reason.trim();
    if trimmed.eq_ignore_ascii_case("LIVE_STREAM_OFFLINE") {
        return true;
    }
    let low = trimmed.to_ascii_lowercase();
    low.starts_with("live_stream_offline:")
        || low.contains("premieres")
        || low.contains("live event will begin")
        || low.contains("starts in")
        || low.contains("upcoming")
}

fn is_terminal_playability_error(err: &YtError) -> bool {
    if is_live_stream_offline_error(err) {
        return true;
    }
    let YtError::Playability { reason, .. } = err else {
        return false;
    };
    let trimmed = reason.trim();
    if trimmed.eq_ignore_ascii_case("ERROR") || trimmed.eq_ignore_ascii_case("UNPLAYABLE") {
        return true;
    }
    let low = trimmed.to_ascii_lowercase();
    low.contains("video is unavailable")
        || low.contains("video unavailable")
        || low.contains("private video")
        || low.contains("video is private")
        || low.contains("has been removed")
        || low.contains("confirm your age")
        || low.contains("members-only")
        || low.contains("members only")
}

fn classify_stream_reason(raw: &str) -> Option<(u8, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "no playable HLS or direct formats in response"
        || trimmed == "no playable formats"
        || trimmed == "Unable to load video stream"
        || trimmed == "Network error while loading video stream"
    {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("LOGIN_REQUIRED") {
        return Some((2, "Sign in required to watch this video".to_string()));
    }
    if trimmed.eq_ignore_ascii_case("LIVE_STREAM_OFFLINE") {
        return Some((
            2,
            "This live stream or premiere has not started yet".to_string(),
        ));
    }
    if trimmed
        .get(..LIVE_STREAM_OFFLINE_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(LIVE_STREAM_OFFLINE_PREFIX))
    {
        let clean = trimmed
            .get(LIVE_STREAM_OFFLINE_PREFIX.len()..)
            .unwrap_or("")
            .trim();
        return if clean.is_empty() {
            Some((
                2,
                "This live stream or premiere has not started yet".to_string(),
            ))
        } else {
            Some((3, clean.to_string()))
        };
    }
    if trimmed.eq_ignore_ascii_case("ERROR") || trimmed.eq_ignore_ascii_case("UNPLAYABLE") {
        return Some((1, "This video is unavailable".to_string()));
    }
    Some((3, trimmed.to_string()))
}

fn select_user_stream_error(errs: &[YtError]) -> String {
    let mut best: Option<(u8, String)> = None;
    let mut saw_network = false;
    let mut saw_forbidden = false;
    let mut saw_rate_limit = false;

    let mut consider = |tier: u8, msg: String| {
        if best.as_ref().is_none_or(|(b_tier, _)| tier >= *b_tier) {
            best = Some((tier, msg));
        }
    };

    for err in errs {
        match err {
            YtError::Playability { reason, .. } => {
                if let Some((tier, msg)) = classify_stream_reason(reason) {
                    consider(tier, msg);
                }
            }
            YtError::StreamUnavailable { details, .. } => {
                if let Some((tier, msg)) = classify_stream_reason(details) {
                    consider(tier, msg);
                }
            }
            YtError::AuthRequired(msg) | YtError::AuthFailed(msg) => {
                let m = msg.trim();
                if !m.is_empty() {
                    consider(2, m.to_string());
                }
            }
            YtError::Http(_) | YtError::Timeout | YtError::Json(_) => {
                saw_network = true;
            }
            YtError::InvalidProxy(_, _) => {
                consider(2, "Invalid proxy configuration".to_string());
            }
            YtError::HttpStatus { status, .. } => match *status {
                429 => saw_rate_limit = true,
                403 => saw_forbidden = true,
                408 | 500..=599 => saw_network = true,
                451 => consider(
                    2,
                    "This video is unavailable due to regional or legal restrictions (HTTP 451)"
                        .to_string(),
                ),
                401 => consider(1, "Stream authorization required (HTTP 401)".to_string()),
                400 => consider(1, "Stream request rejected (HTTP 400)".to_string()),
                404 => consider(1, "Video stream unavailable (HTTP 404)".to_string()),
                410 => consider(1, "Video stream expired (HTTP 410)".to_string()),
                _ => {}
            },
            YtError::UnexpectedResponse(msg) => {
                let low = msg.to_ascii_lowercase();
                if low.contains("hls")
                    || low.contains("fetch")
                    || low.contains("timeout")
                    || low.contains("timed out")
                    || low.contains("retry")
                    || low.contains("retries")
                    || low.contains("exhausted")
                {
                    saw_network = true;
                }
            }
            _ => {}
        }
    }

    if let Some((tier, msg)) = &best
        && *tier >= 2
    {
        msg.clone()
    } else if saw_rate_limit {
        "Too many requests (HTTP 429)".to_string()
    } else if saw_network {
        "Network error while loading video stream".to_string()
    } else if saw_forbidden {
        "Stream access blocked (HTTP 403)".to_string()
    } else if let Some((_, msg)) = best {
        msg
    } else {
        "Unable to load video stream".to_string()
    }
}

fn check_playability(r: &Value, client: &'static str) -> Result<()> {
    let status = r
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("");
    if status != "OK" {
        let reason = r
            .pointer("/playabilityStatus/reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                let renderer =
                    r.pointer("/playabilityStatus/errorScreen/playerErrorMessageRenderer")?;
                let main_reason = renderer
                    .get("reason")
                    .map(crate::json::text)
                    .unwrap_or_default();
                let main_trimmed = main_reason.trim();
                if main_trimmed.is_empty() {
                    return None;
                }
                let sub_reason = renderer
                    .get("subreason")
                    .map(crate::json::text)
                    .unwrap_or_default();
                let sub_trimmed = sub_reason.trim();
                if !sub_trimmed.is_empty() && !sub_trimmed.eq_ignore_ascii_case(main_trimmed) {
                    Some(format!("{main_trimmed} — {sub_trimmed}"))
                } else {
                    Some(main_trimmed.to_string())
                }
            })
            .or_else(|| {
                r.pointer("/playabilityStatus/messages")
                    .and_then(Value::as_array)
                    .and_then(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .find(|s| !s.is_empty())
                            .map(str::to_string)
                    })
            })
            .or_else(|| {
                let slate = r.pointer(
                    "/playabilityStatus/liveStreamability/liveStreamabilityRenderer/offlineSlate/liveStreamOfflineSlateRenderer",
                )?;
                let main = slate
                    .get("mainText")
                    .map(crate::json::text)
                    .unwrap_or_default();
                let main_trimmed = main.trim();
                if main_trimmed.is_empty() {
                    return None;
                }
                let sub = slate
                    .get("subtitleText")
                    .map(crate::json::text)
                    .unwrap_or_default();
                let sub_trimmed = sub.trim();
                if !sub_trimmed.is_empty() && !sub_trimmed.eq_ignore_ascii_case(main_trimmed) {
                    Some(format!("{main_trimmed} — {sub_trimmed}"))
                } else {
                    Some(main_trimmed.to_string())
                }
            })
            .unwrap_or_else(|| status.to_string());
        let reason = if status.eq_ignore_ascii_case("LIVE_STREAM_OFFLINE")
            && !reason.eq_ignore_ascii_case("LIVE_STREAM_OFFLINE")
            && !reason
                .to_ascii_lowercase()
                .starts_with("live_stream_offline:")
        {
            format!("{LIVE_STREAM_OFFLINE_PREFIX} {reason}")
        } else {
            reason
        };
        return Err(YtError::Playability { client, reason });
    }
    Ok(())
}

pub(crate) fn build_player_payload(
    video_id: &str,
    client: Option<Value>,
    po_token: Option<&str>,
    signature_timestamp: Option<u64>,
) -> Value {
    let mut body = json!({
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    });
    if let Some(client_val) = client {
        body["context"] = json!({ "client": client_val });
    }
    if let Some(po) = po_token.filter(|s| !s.is_empty()) {
        body["serviceIntegrityDimensions"] = json!({ "poToken": po });
    }
    if let Some(sts) = signature_timestamp {
        body["playbackContext"] = json!({
            "contentPlaybackContext": {
                "signatureTimestamp": sts,
                "html5Preference": "HTML5_PREF_WANTS",
            }
        });
    }
    body
}

pub fn parse_hls_master(text: &str) -> (Vec<StreamFormat>, Vec<StreamFormat>) {
    let attr = |l: &str, k: &str| -> Option<String> {
        let rest = l.split(&format!("{k}=")).nth(1)?;
        Some(if let Some(q) = rest.strip_prefix('"') {
            q.split('"').next()?.to_string()
        } else {
            rest.split(',').next()?.to_string()
        })
    };

    let mut out: Vec<StreamFormat> = Vec::new();
    let mut out_is_hdr: Vec<bool> = Vec::new();
    let mut audio: Vec<StreamFormat> = Vec::new();
    let mut lines = text.lines();
    while let Some(l) = lines.next() {
        if l.starts_with("#EXT-X-MEDIA") && l.contains("TYPE=AUDIO") {
            if let Some(name) = hls_media_name(l)
                && !audio
                    .iter()
                    .any(|a| a.audio_language.as_deref() == Some(name.as_str()))
            {
                audio.push(StreamFormat {
                    mime: "audio/hls".into(),
                    is_audio: true,
                    audio_default: name.to_lowercase().contains("original")
                        || l.contains("DEFAULT=YES"),
                    quality_label: attr(l, "LANGUAGE").unwrap_or_default(),
                    audio_language: Some(name),
                    ..Default::default()
                });
            }
            continue;
        }
        if !l.starts_with("#EXT-X-STREAM-INF") {
            continue;
        }
        let Some(url) = lines.next() else { break };
        let (w, h) = attr(l, "RESOLUTION")
            .and_then(|r| {
                r.split_once('x')
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            })
            .unwrap_or((0, 0));
        let fps = attr(l, "FRAME-RATE")
            .and_then(|f| f.parse::<f64>().ok())
            .map(|f| f.max(0.0).round() as u32)
            .unwrap_or(0);
        let bitrate = attr(l, "BANDWIDTH")
            .and_then(|b| b.parse().ok())
            .unwrap_or(0);
        let class = quality_class(w, h);
        let codecs = attr(l, "CODECS").unwrap_or_default();
        let is_hdr = is_hdr_codecs(&codecs)
            || matches!(
                attr(l, "VIDEO-RANGE")
                    .unwrap_or_default()
                    .to_ascii_uppercase()
                    .as_str(),
                "PQ" | "HLG"
            );
        let label = format!(
            "{class}p{}",
            if fps > 30 {
                fps.to_string()
            } else {
                String::new()
            }
        );
        if let Some(pos) = out
            .iter()
            .position(|e| quality_class(e.width, e.height) == class && e.fps == fps)
        {
            let e = &mut out[pos];
            let e_is_hdr = out_is_hdr[pos];
            if (!is_hdr, bitrate) > (!e_is_hdr, e.bitrate) {
                e.bitrate = bitrate;
                e.url = url.trim().to_string();
                e.codecs = codecs;
                e.width = w;
                e.height = h;
                e.quality_label = label;
                out_is_hdr[pos] = is_hdr;
            }
            continue;
        }
        out_is_hdr.push(is_hdr);
        out.push(StreamFormat {
            itag: 0,
            url: url.trim().to_string(),
            mime: "application/vnd.apple.mpegurl".into(),
            codecs,
            bitrate,
            width: w,
            height: h,
            fps,
            quality_label: label,
            ..Default::default()
        });
    }

    if audio.len() < 2 {
        audio.clear();
    }
    out.sort_by_key(|a| std::cmp::Reverse((a.height, a.fps, a.bitrate)));
    (out, audio)
}

pub fn hls_media_name(l: &str) -> Option<String> {
    let rest = l
        .split(",NAME=\"")
        .nth(1)
        .or_else(|| l.split(":NAME=\"").nth(1))?;
    Some(rest.split('"').next()?.to_string())
}

pub fn hls_audio_choice(
    info: &StreamInfo,
    picked: Option<&str>,
    original_audio: bool,
    ui_language: &str,
) -> Option<String> {
    if info.audio.is_empty() {
        return None;
    }
    if let Some(p) = picked {
        return Some(p.to_string());
    }
    let original = info
        .audio
        .iter()
        .find(|a| a.audio_default)
        .and_then(|a| a.audio_language.clone());
    if !original_audio {
        let lang = ui_language.trim();
        if !lang.is_empty()
            && let Some(a) = info.audio.iter().find(|a| {
                a.audio_language.as_deref().is_some_and(|al| {
                    audio_lang_matches(&a.quality_label, lang) || audio_lang_matches(al, lang)
                })
            })
        {
            return a.audio_language.clone();
        }
    }
    original
}

fn parse_format(f: &Value) -> Option<StreamFormat> {
    let url = f.get("url")?.as_str()?.to_string();
    let mime_full = f.get("mimeType").and_then(Value::as_str).unwrap_or("");
    let (mime, codecs) = match mime_full.split_once(';') {
        Some((m, c)) => (
            m.trim().to_string(),
            c.trim()
                .trim_start_matches("codecs=")
                .trim_matches('"')
                .to_string(),
        ),
        None => (mime_full.to_string(), String::new()),
    };
    let is_audio = mime.starts_with("audio");
    Some(StreamFormat {
        itag: f.get("itag").and_then(Value::as_u64).unwrap_or(0) as u32,
        url,
        is_audio,
        bitrate: f.get("bitrate").and_then(Value::as_u64).unwrap_or(0),
        width: f.get("width").and_then(Value::as_u64).unwrap_or(0) as u32,
        height: f.get("height").and_then(Value::as_u64).unwrap_or(0) as u32,
        fps: f.get("fps").and_then(Value::as_u64).unwrap_or(0) as u32,
        quality_label: f
            .get("qualityLabel")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        audio_language: f
            .pointer("/audioTrack/displayName")
            .and_then(Value::as_str)
            .map(str::to_string),
        audio_default: if f.get("audioTrack").is_some() {
            f.pointer("/audioTrack/audioIsDefault")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        } else {
            true
        },
        content_length: f
            .get("contentLength")
            .and_then(Value::as_str)
            .and_then(|c| c.parse().ok()),
        is_muxed: false,
        mime,
        codecs,
    })
}

fn parse_player(r: &Value) -> StreamInfo {
    let vd = r.get("videoDetails").unwrap_or(&Value::Null);
    let sd = r.get("streamingData").unwrap_or(&Value::Null);
    let mut info = StreamInfo {
        id: s(vd, "/videoId").unwrap_or_default(),
        title: s(vd, "/title").unwrap_or_default(),
        author: s(vd, "/author").unwrap_or_default(),
        channel_id: s(vd, "/channelId").unwrap_or_default(),
        length_secs: s(vd, "/lengthSeconds")
            .and_then(|x| x.parse().ok())
            .unwrap_or(0),
        view_count: s(vd, "/viewCount").and_then(|x| x.parse().ok()),
        description: s(vd, "/shortDescription").unwrap_or_default(),
        is_live: vd.get("isLive").and_then(Value::as_bool).unwrap_or(false),
        hls_url: s(sd, "/hlsManifestUrl"),
        ..Default::default()
    };
    for f in sd
        .get("adaptiveFormats")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(sf) = parse_format(f) {
            if sf.is_audio {
                info.audio.push(sf);
            } else {
                info.video.push(sf);
            }
        }
    }
    for f in sd
        .get("formats")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(mut sf) = parse_format(f) {
            sf.is_muxed = true;
            info.muxed.push(sf);
        }
    }
    for t in r
        .pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let base_url = s(t, "/baseUrl").unwrap_or_default();
        if base_url.is_empty() {
            continue;
        }
        info.captions.push(CaptionTrack {
            lang: s(t, "/languageCode").unwrap_or_default(),
            name: t.get("name").map(crate::json::text).unwrap_or_default(),
            url: crate::transcript::build_timedtext_url(&base_url, "vtt", None),
            base_url,
            auto: t.get("kind").and_then(Value::as_str) == Some("asr"),
            is_translatable: t
                .get("isTranslatable")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }
    if let Some(spec) = r
        .pointer("/storyboards/playerStoryboardSpecRenderer/spec")
        .and_then(Value::as_str)
    {
        info.storyboard = parse_storyboard(spec);
    }
    info.video
        .sort_by_key(|a| std::cmp::Reverse((a.height, a.fps, a.bitrate)));
    info.audio.sort_by_key(|a| std::cmp::Reverse(a.bitrate));
    info
}

pub fn parse_storyboard(spec: &str) -> Option<Storyboard> {
    let mut parts = spec.split('|');
    let base = parts.next()?;
    let levels: Vec<&str> = parts.collect();
    let (li, lvl) = levels.iter().enumerate().next_back()?;
    let f: Vec<&str> = lvl.split('#').collect();
    if f.len() < 8 {
        return None;
    }
    let url = base.replace("$L", &li.to_string()).replace("$N", f[6]) + &format!("&sigh={}", f[7]);
    Some(Storyboard {
        url_template: url,
        width: f[0].parse().ok()?,
        height: f[1].parse().ok()?,
        count: f[2].parse().ok()?,
        cols: f[3].parse().ok()?,
        rows: f[4].parse().ok()?,
        interval_ms: f[5].parse().ok()?,
    })
}

pub fn quality_class(width: u32, height: u32) -> u32 {
    if width == 0 && height == 0 {
        return 0;
    }
    const LADDER: [u32; 9] = [144, 240, 360, 480, 720, 1080, 1440, 2160, 4320];
    let (short, long) = (width.min(height), width.max(height));
    let eq = if width == 0 {
        height
    } else {
        short.max(long * 9 / 16)
    };
    LADDER
        .iter()
        .copied()
        .min_by_key(|l| (*l as i64 - eq as i64).abs())
        .unwrap_or(eq)
}

pub fn fmt_class(f: &StreamFormat) -> u32 {
    quality_class(f.width, f.height)
}

pub fn is_hdr_codecs(codecs: &str) -> bool {
    codecs.to_lowercase().split(',').map(str::trim).any(|c| {
        if c.starts_with("vp9.2")
            || c.starts_with("vp09.02")
            || c.starts_with("dvh1")
            || c.starts_with("dvhe")
            || c.starts_with("hvc1.2.4")
            || c.starts_with("hev1.2.4")
        {
            return true;
        }
        if c.starts_with("av01") {
            let mut parts = c.split('.');
            if parts.nth(3) == Some("10") {
                let transfer = parts.nth(3);
                return transfer.is_none() || matches!(transfer, Some("16" | "18"));
            }
        }
        false
    })
}

fn canonical_lang_code(raw: &str) -> String {
    let norm = raw.trim().to_lowercase();
    if norm.is_empty() {
        return String::new();
    }
    const ALIASES: &[(&str, &[&str])] = &[
        (
            "en",
            &[
                "en",
                "eng",
                "english",
                "tiếng anh",
                "tieng anh",
                "bahasa inggris",
                "bahasa inggeris",
            ],
        ),
        ("vi", &["vi", "vie", "vietnamese", "tiếng việt", "tieng viet"]),
        ("ja", &["ja", "jpn", "japanese", "日本語", "tiếng nhật", "tieng nhat"]),
        ("de", &["de", "deu", "ger", "german", "deutsch", "tiếng đức", "tieng duc"]),
        (
            "fr",
            &["fr", "fra", "fre", "french", "français", "francais", "tiếng pháp", "tieng phap"],
        ),
        (
            "es",
            &[
                "es",
                "spa",
                "spanish",
                "español",
                "espanol",
                "tiếng tây ban nha",
                "tieng tay ban nha",
            ],
        ),
        ("ko", &["ko", "kor", "korean", "한국어", "tiếng hàn", "tieng han"]),
        (
            "zh",
            &[
                "zh",
                "zho",
                "chi",
                "chinese",
                "中文",
                "普通话",
                "國語",
                "简体中文",
                "繁體中文",
                "tiếng trung",
                "tieng trung",
            ],
        ),
        ("ru", &["ru", "rus", "russian", "русский", "tiếng nga", "tieng nga"]),
        (
            "id",
            &[
                "id",
                "ind",
                "indonesian",
                "bahasa indonesia",
                "tiếng indonesia",
                "tieng indonesia",
            ],
        ),
        (
            "ms",
            &["ms", "msa", "may", "malay", "bahasa melayu", "tiếng mã lai", "tieng ma lai"],
        ),
    ];
    for &(code, names) in ALIASES {
        if names.iter().any(|&name| {
            norm == name
                || norm
                    .strip_prefix(name)
                    .is_some_and(|rest| rest.starts_with(['-', '_', ' ', '(']))
        }) {
            return code.to_string();
        }
    }
    if norm.starts_with("tiếng ")
        || norm.starts_with("tieng ")
        || norm.starts_with("bahasa ")
    {
        return norm
            .split('(')
            .next()
            .unwrap_or(&norm)
            .trim()
            .to_string();
    }
    norm.split(['-', '_', ' ', '('])
        .next()
        .unwrap_or(&norm)
        .to_string()
}

pub fn audio_lang_matches(track_lang: &str, wanted: &str) -> bool {
    let t = track_lang.trim().to_lowercase();
    let w = wanted.trim().to_lowercase();
    if t.is_empty() || w.is_empty() {
        return false;
    }
    if t == w {
        return true;
    }
    let tc = canonical_lang_code(&t);
    let wc = canonical_lang_code(&w);
    !tc.is_empty() && tc == wc
}

pub fn normalize_codec_pref(pref: &str) -> &'static str {
    let p = pref.trim();
    if p.eq_ignore_ascii_case("av1") || p.eq_ignore_ascii_case("av01") {
        "av1"
    } else if p.eq_ignore_ascii_case("vp9") || p.eq_ignore_ascii_case("vp09") {
        "vp9"
    } else if p.eq_ignore_ascii_case("h264")
        || p.eq_ignore_ascii_case("avc")
        || p.eq_ignore_ascii_case("avc1")
        || p.eq_ignore_ascii_case("avc3")
    {
        "h264"
    } else if p.eq_ignore_ascii_case("hevc")
        || p.eq_ignore_ascii_case("h265")
        || p.eq_ignore_ascii_case("hvc1")
        || p.eq_ignore_ascii_case("hev1")
    {
        "hevc"
    } else {
        ""
    }
}

pub fn pick_formats<'a>(
    info: &'a StreamInfo,
    prefs: &FormatPreferences,
) -> (Option<&'a StreamFormat>, Option<&'a StreamFormat>) {
    let pref = normalize_codec_pref(&prefs.codec_pref);
    let codec_rank = |f: &StreamFormat| -> u32 {
        let c = f.codecs.to_ascii_lowercase();
        let kind = if c.contains("av01") {
            "av1"
        } else if c.contains("vp9") || c.contains("vp09") {
            "vp9"
        } else if c.contains("hvc1")
            || c.contains("hev1")
            || c.contains("dvh1")
            || c.contains("dvhe")
        {
            "hevc"
        } else if c.contains("avc1") || c.contains("avc3") || c.is_empty() {
            "h264"
        } else {
            "other"
        };
        match (pref, kind) {
            ("av1", "av1") | ("vp9", "vp9") | ("h264", "h264") | ("hevc", "hevc") => 4,
            (_, "vp9") => 3,
            (_, "h264") => 2,
            (_, "av1") => 1,
            _ => 0,
        }
    };
    let sdr = |f: &StreamFormat| -> u8 { (!is_hdr_codecs(&f.codecs)) as u8 };
    let video = info
        .video
        .iter()
        .filter(|f| prefs.max_height == 0 || fmt_class(f) <= prefs.max_height)
        .max_by_key(|f| {
            if prefs.enhanced_bitrate {
                (
                    fmt_class(f),
                    sdr(f),
                    f.fps,
                    (f.bitrate / 1000) as u32,
                    codec_rank(f),
                )
            } else {
                (
                    fmt_class(f),
                    sdr(f),
                    f.fps,
                    codec_rank(f),
                    (f.bitrate / 1000) as u32,
                )
            }
        })
        .or_else(|| info.video.iter().min_by_key(|f| fmt_class(f)));

    let audio = {
        let mut cands: Vec<&StreamFormat> = info.audio.iter().collect();
        let filter_by_lang = |list: &[&'a StreamFormat], pref: &str| -> Vec<&'a StreamFormat> {
            let trimmed = pref.trim();
            if trimmed.is_empty() {
                return Vec::new();
            }
            let exact: Vec<&'a StreamFormat> = list
                .iter()
                .copied()
                .filter(|a| {
                    a.audio_language
                        .as_deref()
                        .is_some_and(|al| al.trim().eq_ignore_ascii_case(trimmed))
                })
                .collect();
            if !exact.is_empty() {
                return exact;
            }
            list.iter()
                .copied()
                .filter(|a| {
                    a.audio_language
                        .as_deref()
                        .is_some_and(|al| audio_lang_matches(al, trimmed))
                })
                .collect()
        };
        if let Some(lang) = prefs.audio_lang.as_deref() {
            let matched = filter_by_lang(&cands, lang);
            if !matched.is_empty() {
                cands = matched;
            }
        } else if !prefs.original_audio && !prefs.ui_language.is_empty() {
            let matched = filter_by_lang(&cands, &prefs.ui_language);
            if !matched.is_empty() {
                cands = matched;
            } else {
                let d: Vec<&StreamFormat> =
                    cands.iter().copied().filter(|a| a.audio_default).collect();
                if !d.is_empty() {
                    cands = d;
                }
            }
        } else {
            let d: Vec<&StreamFormat> = cands.iter().copied().filter(|a| a.audio_default).collect();
            if !d.is_empty() {
                cands = d;
            }
        }
        cands
            .into_iter()
            .max_by_key(|a| (a.codecs.contains("opus") as u8, a.bitrate))
    };

    (video, audio)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_codec_detection() {
        for hdr in [
            "vp9.2",
            "vp09.02.51.10.01.09.18.09.00",
            "av01.0.08M.10.0.110.09.18.09.0",
            "vp09.02.40.10.01.09.18.09.00,mp4a.40.2",
        ] {
            assert!(is_hdr_codecs(hdr), "{hdr}");
        }
        for sdr in [
            "vp9",
            "vp09.00.40.08",
            "av01.0.08M.08",
            "avc1.640028",
            "avc1.4D401F,mp4a.40.2",
            "",
        ] {
            assert!(!is_hdr_codecs(sdr), "{sdr}");
        }
    }

    #[test]
    fn audio_language_matching_normalizes_codes_and_names() {
        let mk_audio = |lang: &str, bitrate: u64, default: bool| StreamFormat {
            itag: bitrate as u32,
            url: format!("https://example.com/{lang}"),
            mime: "audio/webm".into(),
            codecs: "opus".into(),
            bitrate,
            audio_language: Some(lang.into()),
            audio_default: default,
            is_audio: true,
            ..Default::default()
        };
        let info = StreamInfo {
            audio: vec![
                mk_audio("English", 128_000, true),
                mk_audio("Tiếng Việt", 128_000, false),
                mk_audio("日本語", 128_000, false),
                mk_audio("Deutsch", 128_000, false),
                mk_audio("Français", 128_000, false),
                mk_audio("Español", 128_000, false),
                mk_audio("한국어", 128_000, false),
                mk_audio("Chinese", 128_000, false),
            ],
            ..Default::default()
        };

        for (wanted, expected) in [
            ("en", "English"),
            ("VI-vn", "Tiếng Việt"),
            ("ja", "日本語"),
            ("de", "Deutsch"),
            ("fr", "Français"),
            ("es", "Español"),
            ("ko", "한국어"),
            ("zh-CN", "Chinese"),
        ] {
            let prefs = FormatPreferences {
                audio_lang: Some(wanted.into()),
                ..Default::default()
            };
            let (_, picked) = pick_formats(&info, &prefs);
            assert_eq!(
                picked.and_then(|a| a.audio_language.as_deref()),
                Some(expected),
                "wanted={wanted}"
            );

            let ui_prefs = FormatPreferences {
                original_audio: false,
                ui_language: wanted.into(),
                ..Default::default()
            };
            let (_, picked_ui) = pick_formats(&info, &ui_prefs);
            assert_eq!(
                picked_ui.and_then(|a| a.audio_language.as_deref()),
                Some(expected),
                "ui_language={wanted}"
            );
        }
    }

    #[test]
    fn player_payload_includes_po_token_and_sts() {
        let payload = build_player_payload(
            "dQw4w9WgXcQ",
            Some(json!({ "clientName": "ANDROID_VR" })),
            Some("po_tok_ws"),
            Some(19999),
        );
        assert_eq!(payload["videoId"], "dQw4w9WgXcQ");
        assert_eq!(payload["contentCheckOk"], true);
        assert_eq!(payload["racyCheckOk"], true);
        assert_eq!(payload["serviceIntegrityDimensions"]["poToken"], "po_tok_ws");
        assert_eq!(
            payload["playbackContext"]["contentPlaybackContext"]["signatureTimestamp"],
            19999
        );
        assert_eq!(payload["context"]["client"]["clientName"], "ANDROID_VR");
    }

    #[test]
    fn check_playability_and_parse_player_work_for_authed_responses() {
        let ok_resp = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": {
                "videoId": "vid12345678",
                "title": "Age Restricted Demo",
                "author": "Channel",
                "channelId": "UC123",
                "lengthSeconds": "120",
                "shortDescription": "Desc"
            },
            "streamingData": {
                "formats": [{
                    "itag": 18,
                    "url": "https://example.com/18.mp4",
                    "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"",
                    "bitrate": 500000,
                    "width": 640,
                    "height": 360
                }]
            }
        });
        check_playability(&ok_resp, "WEB").unwrap();
        let info = parse_player(&ok_resp);
        assert_eq!(info.id, "vid12345678");
        assert_eq!(info.muxed.len(), 1);

        let err_resp = json!({
            "playabilityStatus": {
                "status": "LOGIN_REQUIRED",
                "reason": "Sign in to confirm your age"
            }
        });
        assert!(matches!(
            check_playability(&err_resp, "TVHTML5"),
            Err(YtError::Playability { client: "TVHTML5", .. })
        ));
    }

    #[tokio::test]
    async fn finalize_authed_player_sets_stream_source() {
        let client = YtClient::new(Default::default()).unwrap();
        let ok_resp = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": {
                "videoId": "vid12345678",
                "title": "Age Restricted Demo",
                "author": "Channel",
                "channelId": "UC123",
                "lengthSeconds": "120"
            },
            "streamingData": {
                "formats": [{
                    "itag": 18,
                    "url": "https://example.com/18.mp4",
                    "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"",
                    "bitrate": 500000,
                    "width": 640,
                    "height": 360
                }]
            }
        });

        let tv = client
            .finalize_authed_player(&ok_resp, "TVHTML5", StreamSource::TvHtml5, crate::auth::TV_UA)
            .await
            .unwrap();
        assert_eq!(tv.source, StreamSource::TvHtml5);
        assert_eq!(tv.source.as_str(), "tv_html5");

        let web = client
            .finalize_authed_player(
                &ok_resp,
                "WEB",
                StreamSource::WebAuthed,
                crate::config::BROWSER_UA,
            )
            .await
            .unwrap();
        assert_eq!(web.source, StreamSource::WebAuthed);
        assert_eq!(web.source.as_str(), "web_authed");
    }

    #[tokio::test]
    #[ignore]
    async fn live_visionos_and_kids_ios_streams() {
        let client = YtClient::new(Default::default()).unwrap();
        let regular = client.get_streams("dQw4w9WgXcQ").await.unwrap();
        assert_eq!(regular.source, StreamSource::VisionOs);
        assert!(regular.hls_url.is_some());
        assert!(regular.video.iter().any(|v| v.height >= 1080));

        let kids = client.get_streams("e_04ZrNroTo").await.unwrap();
        assert!(matches!(
            kids.source,
            StreamSource::Ios | StreamSource::IosProducer | StreamSource::VisionOs
        ));
        assert!(kids.hls_url.is_some() || !kids.muxed.is_empty() || !kids.video.is_empty());
        assert!(
            kids.video
                .iter()
                .chain(kids.muxed.iter())
                .any(|v| v.height >= 360)
        );
    }

    #[test]
    fn stream_user_agent_supports_visionos_and_tvhtml5() {
        assert_eq!(
            stream_user_agent("https://manifest.googlevideo.com/x?c=VISIONOS"),
            VISION_UA
        );
        assert_eq!(
            stream_user_agent("https://r1.googlevideo.com/videoplayback?c=TVHTML5"),
            crate::auth::TV_UA
        );
        assert_eq!(
            stream_user_agent("https://r1.googlevideo.com/videoplayback?c=ANDROID_VR"),
            ANDROID_VR_UA
        );
        assert_eq!(
            stream_user_agent("https://r1.googlevideo.com/videoplayback?c=IOS"),
            IOS_UA
        );
    }

    #[test]
    fn multi_audio_track_without_default_flag_is_not_default() {
        let dubbed = json!({
            "itag": 251,
            "url": "https://example.com/es.webm",
            "mimeType": "audio/webm; codecs=\"opus\"",
            "bitrate": 128000,
            "audioTrack": { "displayName": "Spanish", "id": "es.4" }
        });
        let single = json!({
            "itag": 251,
            "url": "https://example.com/orig.webm",
            "mimeType": "audio/webm; codecs=\"opus\"",
            "bitrate": 128000
        });
        assert!(!parse_format(&dubbed).unwrap().audio_default);
        assert!(parse_format(&single).unwrap().audio_default);
    }

    #[test]
    fn hls_master_rounds_fps_and_pick_formats_normalizes_codec_pref() {
        let master = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=4000000,CODECS=\"avc1.64002a\",RESOLUTION=1920x1080,FRAME-RATE=59.94
v60.m3u8
";
        let (video, _) = parse_hls_master(master);
        assert_eq!(video[0].fps, 60);
        assert_eq!(video[0].quality_label, "1080p60");

        let info = StreamInfo {
            video: vec![
                StreamFormat {
                    itag: 1,
                    width: 1920,
                    height: 1080,
                    fps: 30,
                    bitrate: 2_000_000,
                    codecs: "avc1.640028".into(),
                    ..Default::default()
                },
                StreamFormat {
                    itag: 2,
                    width: 1920,
                    height: 1080,
                    fps: 30,
                    bitrate: 2_000_000,
                    codecs: "hvc1.1.6.L120.90".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let hevc_prefs = FormatPreferences {
            codec_pref: "HVC1".into(),
            ..Default::default()
        };
        let (picked_hevc, _) = pick_formats(&info, &hevc_prefs);
        assert_eq!(picked_hevc.unwrap().itag, 2);

        let avc_prefs = FormatPreferences {
            codec_pref: "AVC1".into(),
            ..Default::default()
        };
        let (picked_avc, _) = pick_formats(&info, &avc_prefs);
        assert_eq!(picked_avc.unwrap().itag, 1);
    }

    #[tokio::test]
    async fn get_streams_rejects_invalid_video_id_immediately() {
        let client = YtClient::new(Default::default()).unwrap();
        let err = client
            .get_streams("sb-acq-c-projectemu-wn-NNDc")
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "This video is unavailable");
        assert!(!err.to_string().contains("visionOS"));
        assert!(!err.to_string().contains("sb-acq-c-projectemu"));
    }

    #[test]
    fn check_playability_extracts_error_screen_and_user_error_is_clean() {
        let screen_resp = json!({
            "playabilityStatus": {
                "status": "ERROR",
                "errorScreen": {
                    "playerErrorMessageRenderer": {
                        "reason": { "simpleText": "Video unavailable" },
                        "subreason": { "simpleText": "This video is not available" }
                    }
                }
            }
        });
        let err = check_playability(&screen_resp, "WEB").unwrap_err();
        match &err {
            YtError::Playability { reason, .. } => {
                assert_eq!(reason, "Video unavailable — This video is not available");
            }
            other => panic!("unexpected error variant: {other:?}"),
        }

        let errs = vec![
            YtError::Playability {
                client: "visionOS",
                reason: "This video is unavailable".into(),
            },
            YtError::Playability {
                client: "iOS",
                reason: "This video is unavailable".into(),
            },
            YtError::Playability {
                client: "AndroidVR",
                reason: "ERROR".into(),
            },
        ];
        assert_eq!(select_user_stream_error(&errs), "This video is unavailable");
    }

    #[test]
    fn stream_user_agent_and_source_cover_all_variants() {
        let cases = [
            (StreamSource::VisionOs, VISION_UA),
            (StreamSource::Ios, IOS_UA),
            (StreamSource::IosProducer, IOS_PRODUCER_UA),
            (StreamSource::Android, ANDROID_UA),
            (StreamSource::AndroidVr, ANDROID_VR_UA),
            (StreamSource::TvHtml5, crate::auth::TV_UA),
            (StreamSource::WebSafari, WEB_SAFARI_UA),
            (StreamSource::Mweb, MWEB_UA),
            (StreamSource::WebAuthed, crate::config::BROWSER_UA),
        ];
        for (source, expected) in cases {
            assert_eq!(source.user_agent(), expected, "source={source}");
        }
        assert_eq!(
            stream_user_agent("https://r1.googlevideo.com/videoplayback?c=ANDROID_VR"),
            ANDROID_VR_UA
        );
        assert_eq!(
            stream_user_agent("https://r1.googlevideo.com/videoplayback?c=ANDROID"),
            ANDROID_UA
        );
        assert_eq!(
            stream_user_agent("https://r1.googlevideo.com/videoplayback?c=IOS_PRODUCER"),
            IOS_PRODUCER_UA
        );
        assert_eq!(
            stream_user_agent("https://r1.googlevideo.com/videoplayback?c=IOS"),
            IOS_UA
        );
        assert_eq!(
            stream_user_agent("https://manifest.googlevideo.com/api/manifest/hls_playlist/c/VISIONOS"),
            VISION_UA
        );
        assert_eq!(
            stream_user_agent("https://r1.googlevideo.com/videoplayback?c=TVHTML5"),
            crate::auth::TV_UA
        );
        assert_eq!(
            stream_user_agent("https://r1.googlevideo.com/videoplayback?c=WEB"),
            crate::config::BROWSER_UA
        );
    }

    #[test]
    fn select_user_stream_error_preserves_login_network_and_http_statuses() {
        let login_and_wrapper = vec![
            YtError::Playability {
                client: "visionOS",
                reason: "LOGIN_REQUIRED".into(),
            },
            YtError::StreamUnavailable {
                video_id: "vid12345678".into(),
                details: "Unable to load video stream".into(),
            },
        ];
        assert_eq!(
            select_user_stream_error(&login_and_wrapper),
            "Sign in required to watch this video"
        );

        let http_err = reqwest::Client::new()
            .get("://invalid")
            .build()
            .unwrap_err();
        let http_and_wrapper = vec![
            YtError::Http(http_err),
            YtError::StreamUnavailable {
                video_id: "vid12345678".into(),
                details: "Unable to load video stream".into(),
            },
        ];
        assert_eq!(
            select_user_stream_error(&http_and_wrapper),
            "Network error while loading video stream"
        );

        let timeout_and_wrapper = vec![
            YtError::Timeout,
            YtError::StreamUnavailable {
                video_id: "vid12345678".into(),
                details: "Unable to load video stream".into(),
            },
        ];
        assert_eq!(
            select_user_stream_error(&timeout_and_wrapper),
            "Network error while loading video stream"
        );

        let forbidden = vec![YtError::HttpStatus {
            status: 403,
            url: "https://r1.googlevideo.com/videoplayback".into(),
            body: String::new(),
        }];
        assert_eq!(
            select_user_stream_error(&forbidden),
            "Stream access blocked (HTTP 403)"
        );

        let rate_limited = vec![
            YtError::HttpStatus {
                status: 403,
                url: "https://r1.googlevideo.com/videoplayback".into(),
                body: String::new(),
            },
            YtError::HttpStatus {
                status: 429,
                url: "https://www.youtube.com/youtubei/v1/player".into(),
                body: String::new(),
            },
        ];
        assert_eq!(
            select_user_stream_error(&rate_limited),
            "Too many requests (HTTP 429)"
        );

        let server_err = vec![YtError::HttpStatus {
            status: 503,
            url: "https://r1.googlevideo.com/videoplayback".into(),
            body: String::new(),
        }];
        assert_eq!(
            select_user_stream_error(&server_err),
            "Network error while loading video stream"
        );

        let unplayable_plus_network = vec![
            YtError::Playability {
                client: "visionOS",
                reason: "ERROR".into(),
            },
            YtError::Timeout,
        ];
        assert_eq!(
            select_user_stream_error(&unplayable_plus_network),
            "Network error while loading video stream"
        );
    }

    #[tokio::test]
    async fn probe_stream_url_accepts_206_and_rejects_403() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for status_line in [
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/10\r\nContent-Length: 1\r\nConnection: close\r\n\r\na",
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ] {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                sock.write_all(status_line.as_bytes()).await.unwrap();
            }
        });

        let client = YtClient::new(Default::default()).unwrap();
        let url_ok = format!("http://{addr}/ok");
        let url_forbidden = format!("http://{addr}/forbidden");

        client.probe_stream_url(&url_ok, ANDROID_UA).await.unwrap();
        let err = client
            .probe_stream_url(&url_forbidden, ANDROID_UA)
            .await
            .unwrap_err();
        assert!(
            matches!(err, YtError::HttpStatus { status: 403, .. }),
            "unexpected err: {err:?}"
        );
        server.await.unwrap();
    }

    #[test]
    fn extract_url_expire_parses_query_path_and_missing() {
        assert_eq!(
            extract_url_expire("https://r1.googlevideo.com/videoplayback?expire=1700000500&itag=18"),
            Some(1700000500)
        );
        assert_eq!(
            extract_url_expire(
                "https://manifest.googlevideo.com/api/manifest/hls_playlist/expire/1700000900/id/abc/playlist/index.m3u8"
            ),
            Some(1700000900)
        );
        assert_eq!(
            extract_url_expire("https://r1.googlevideo.com/videoplayback?itag=18"),
            None
        );
        assert_eq!(
            extract_url_expire("https://r1.googlevideo.com/videoplayback?expire=invalid"),
            None
        );
    }

    #[test]
    fn stream_is_expired_respects_margin_and_earliest_url() {
        let now = 1_700_000_000;
        let fmt = |url: &str| StreamFormat {
            url: url.to_string(),
            ..Default::default()
        };

        let no_expire = StreamInfo {
            hls_url: Some("https://manifest.googlevideo.com/master.m3u8".into()),
            audio: vec![fmt("https://r1.googlevideo.com/videoplayback?itag=140")],
            ..Default::default()
        };
        assert!(!stream_is_expired(&no_expire, now));

        let valid = StreamInfo {
            hls_url: Some(format!(
                "https://manifest.googlevideo.com/api/manifest/expire/{}/master.m3u8",
                now + 301
            )),
            video: vec![fmt(&format!(
                "https://r1.googlevideo.com/videoplayback?expire={}",
                now + 600
            ))],
            ..Default::default()
        };
        assert!(!stream_is_expired(&valid, now));

        let within_margin = StreamInfo {
            hls_url: Some(format!(
                "https://manifest.googlevideo.com/api/manifest/expire/{}/master.m3u8",
                now + 300
            )),
            video: vec![fmt(&format!(
                "https://r1.googlevideo.com/videoplayback?expire={}",
                now + 3600
            ))],
            ..Default::default()
        };
        assert!(stream_is_expired(&within_margin, now));

        let expired_audio = StreamInfo {
            audio: vec![fmt(&format!(
                "https://r1.googlevideo.com/videoplayback?expire={}",
                now - 10
            ))],
            muxed: vec![fmt(&format!(
                "https://r1.googlevideo.com/videoplayback?expire={}",
                now + 3600
            ))],
            ..Default::default()
        };
        assert!(stream_is_expired(&expired_audio, now));
    }

    #[tokio::test]
    async fn probe_stream_info_falls_back_to_muxed_when_highest_video_is_403() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = if req.contains("GET /video_hi ") {
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/10\r\nContent-Length: 1\r\nConnection: close\r\n\r\na"
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let client = YtClient::new(Default::default()).unwrap();
        let mut info = StreamInfo {
            video: vec![StreamFormat {
                url: format!("http://{addr}/video_hi"),
                ..Default::default()
            }],
            muxed: vec![StreamFormat {
                url: format!("http://{addr}/muxed"),
                ..Default::default()
            }],
            ..Default::default()
        };

        client.probe_stream_info(&mut info, ANDROID_UA).await.unwrap();
        assert!(info.video.is_empty());
        assert_eq!(info.muxed.len(), 1);
        server.await.unwrap();
    }

    #[test]
    fn select_user_stream_error_handles_408_json_and_invalid_proxy() {
        let timeout_status = vec![YtError::HttpStatus {
            status: 408,
            url: "https://r1.googlevideo.com/videoplayback".into(),
            body: String::new(),
        }];
        assert_eq!(
            select_user_stream_error(&timeout_status),
            "Network error while loading video stream"
        );

        let json_err = serde_json::from_str::<Value>("not-json").unwrap_err();
        assert_eq!(
            select_user_stream_error(&[YtError::Json(json_err)]),
            "Network error while loading video stream"
        );

        let proxy_err = vec![
            YtError::HttpStatus {
                status: 429,
                url: "https://www.youtube.com/youtubei/v1/player".into(),
                body: String::new(),
            },
            YtError::InvalidProxy("socks5://bad".into(), "invalid url".into()),
        ];
        assert_eq!(
            select_user_stream_error(&proxy_err),
            "Invalid proxy configuration"
        );
    }

    #[test]
    fn stream_cache_is_bounded_and_uses_precomputed_expiry() {
        let client = YtClient::new(Default::default()).unwrap();
        let now = current_unix_secs();
        let expired = StreamInfo {
            id: "expired".into(),
            hls_url: Some(format!(
                "https://manifest.googlevideo.com/api/manifest/expire/{}/master.m3u8",
                now.saturating_sub(10)
            )),
            ..Default::default()
        };
        client.cache_put_stream("expired", &expired);
        assert!(client.cache_get_stream("expired").is_none());

        for i in 0..(STREAM_CACHE_MAX_ENTRIES + 20) {
            let id = format!("vid_{i}");
            let info = StreamInfo {
                id: id.clone(),
                hls_url: Some(format!(
                    "https://manifest.googlevideo.com/api/manifest/expire/{}/master.m3u8",
                    now + 7200
                )),
                hls_master_manifest: Some((
                    "https://manifest.googlevideo.com/master.m3u8".into(),
                    "#EXTM3U\n".into(),
                )),
                ..Default::default()
            };
            client.cache_put_stream(&id, &info);
            assert!(info.hls_master_manifest.is_some());
        }
        let latest_id = format!("vid_{}", STREAM_CACHE_MAX_ENTRIES + 19);
        {
            let cache = client.inner.stream_cache.lock();
            assert_eq!(cache.len(), STREAM_CACHE_MAX_ENTRIES);
            assert!(cache.contains_key(&latest_id));
            assert!(!cache.contains_key("vid_0"));
        }
        let cached = client.cache_get_stream(&latest_id).unwrap();
        assert!(cached.hls_master_manifest.is_none());
    }

    #[test]
    fn stream_user_agent_recognizes_mweb() {
        assert_eq!(
            stream_user_agent("https://r1.googlevideo.com/videoplayback?c=MWEB&itag=18"),
            MWEB_UA
        );
        assert_eq!(
            stream_user_agent("https://manifest.googlevideo.com/api/manifest/hls_playlist/c/MWEB"),
            MWEB_UA
        );
    }

    #[test]
    fn select_user_stream_error_classifies_client_statuses_and_hls_exhaustion() {
        assert_eq!(
            select_user_stream_error(&[YtError::HttpStatus {
                status: 400,
                url: "https://www.youtube.com/youtubei/v1/player".into(),
                body: String::new(),
            }]),
            "Stream request rejected (HTTP 400)"
        );
        assert_eq!(
            select_user_stream_error(&[YtError::HttpStatus {
                status: 401,
                url: "https://r1.googlevideo.com/videoplayback".into(),
                body: String::new(),
            }]),
            "Stream authorization required (HTTP 401)"
        );
        assert_eq!(
            select_user_stream_error(&[YtError::HttpStatus {
                status: 404,
                url: "https://r1.googlevideo.com/videoplayback".into(),
                body: String::new(),
            }]),
            "Video stream unavailable (HTTP 404)"
        );
        assert_eq!(
            select_user_stream_error(&[YtError::HttpStatus {
                status: 410,
                url: "https://r1.googlevideo.com/videoplayback".into(),
                body: String::new(),
            }]),
            "Video stream expired (HTTP 410)"
        );
        assert_eq!(
            select_user_stream_error(&[YtError::HttpStatus {
                status: 451,
                url: "https://r1.googlevideo.com/videoplayback".into(),
                body: String::new(),
            }]),
            "This video is unavailable due to regional or legal restrictions (HTTP 451)"
        );
        assert_eq!(
            select_user_stream_error(&[YtError::UnexpectedResponse(
                "HLS playlist fetch exhausted retries".into()
            )]),
            "Network error while loading video stream"
        );
        assert_eq!(
            select_user_stream_error(&[YtError::UnexpectedResponse(
                "stream fetch timeout".into()
            )]),
            "Network error while loading video stream"
        );
    }

    #[test]
    fn exclude_aware_stream_cache_caps_ttl_to_five_minutes() {
        let client = YtClient::new(Default::default()).unwrap();
        let info = StreamInfo {
            id: "dQw4w9WgXcQ".into(),
            source: StreamSource::Android,
            ..Default::default()
        };
        client.cache_put_stream_with_ttl("dQw4w9WgXcQ", &info, STREAM_EXCLUDED_CACHE_TTL);
        assert!(client.cache_get_stream("dQw4w9WgXcQ").is_some());
        {
            let mut cache = client.inner.stream_cache.lock();
            let entry = cache.get_mut("dQw4w9WgXcQ").unwrap();
            assert_eq!(entry.ttl, STREAM_EXCLUDED_CACHE_TTL);
            entry.inserted_at = Instant::now() - STREAM_EXCLUDED_CACHE_TTL - Duration::from_secs(1);
        }
        assert!(client.cache_get_stream("dQw4w9WgXcQ").is_none());
    }

    #[test]
    fn ipv6_stream_error_and_terminal_playability_detection() {
        let v6_403 = YtError::HttpStatus {
            status: 403,
            url: "https://rr1---sn-a.googlevideo.com/videoplayback?ip=2001%3Adb8%3A%3A1".into(),
            body: String::new(),
        };
        let v4_403 = YtError::HttpStatus {
            status: 403,
            url: "https://rr1---sn-a.googlevideo.com/videoplayback?ip=203.0.113.5".into(),
            body: String::new(),
        };
        assert!(is_ipv6_stream_error(&v6_403));
        assert!(!is_ipv6_stream_error(&v4_403));

        assert!(is_terminal_playability_error(&YtError::Playability {
            client: "visionOS",
            reason: "This video is private".into(),
        }));
        assert!(is_terminal_playability_error(&YtError::Playability {
            client: "visionOS",
            reason: "Sign in to confirm your age".into(),
        }));
        assert!(is_terminal_playability_error(&YtError::Playability {
            client: "visionOS",
            reason: "Join this channel to get access to members-only content".into(),
        }));
        assert!(!is_terminal_playability_error(&YtError::Playability {
            client: "visionOS",
            reason: "Sign in to confirm you're not a bot".into(),
        }));
        assert!(is_terminal_playability_error(&YtError::Playability {
            client: "visionOS",
            reason: "LIVE_STREAM_OFFLINE".into(),
        }));
        assert!(is_terminal_playability_error(&YtError::Playability {
            client: "visionOS",
            reason: "Premieres in 2 hours".into(),
        }));
        assert!(is_terminal_playability_error(&YtError::Playability {
            client: "Android",
            reason: "This live event will begin in 3 days.".into(),
        }));
        assert!(is_terminal_playability_error(&YtError::Playability {
            client: "WEB",
            reason: "Starts in 10 minutes".into(),
        }));
        assert!(is_terminal_playability_error(&YtError::Playability {
            client: "WEB",
            reason: "Upcoming livestream".into(),
        }));

        let localized_premiere = json!({
            "playabilityStatus": {
                "status": "LIVE_STREAM_OFFLINE",
                "reason": "Công chiếu sau 2 giờ"
            }
        });
        let err = check_playability(&localized_premiere, "visionOS").unwrap_err();
        assert!(is_terminal_playability_error(&err));
        assert!(is_live_stream_offline_error(&err));
        assert_eq!(select_user_stream_error(&[err]), "Công chiếu sau 2 giờ");
    }

    #[test]
    fn hls_audio_choice_matches_dash_audio_language_and_hls_quality_label() {
        let dash_info = StreamInfo {
            audio: vec![
                StreamFormat {
                    is_audio: true,
                    audio_default: true,
                    quality_label: String::new(),
                    audio_language: Some("English original".into()),
                    ..Default::default()
                },
                StreamFormat {
                    is_audio: true,
                    audio_default: false,
                    quality_label: String::new(),
                    audio_language: Some("Vietnamese".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            hls_audio_choice(&dash_info, None, false, "vi"),
            Some("Vietnamese".into())
        );
        assert_eq!(
            hls_audio_choice(&dash_info, None, true, "vi"),
            Some("English original".into())
        );
        assert_eq!(
            hls_audio_choice(&dash_info, Some("English original"), false, "vi"),
            Some("English original".into())
        );

        let hls_info = StreamInfo {
            audio: vec![
                StreamFormat {
                    is_audio: true,
                    audio_default: true,
                    quality_label: "en-US".into(),
                    audio_language: Some("English (Original)".into()),
                    ..Default::default()
                },
                StreamFormat {
                    is_audio: true,
                    audio_default: false,
                    quality_label: "ja-JP".into(),
                    audio_language: Some("Dubbed Track".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            hls_audio_choice(&hls_info, None, false, "ja"),
            Some("Dubbed Track".into())
        );
    }

    #[tokio::test]
    async fn probe_stream_info_prunes_unverified_high_res_and_probes_audio() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = if req.contains("GET /v2160 ")
                    || req.contains("GET /v1080 ")
                    || req.contains("GET /a_opus ")
                {
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/10\r\nContent-Length: 1\r\nConnection: close\r\n\r\na"
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let client = YtClient::new(Default::default()).unwrap();
        let mut info = StreamInfo {
            video: vec![
                StreamFormat {
                    height: 2160,
                    url: format!("http://{addr}/v2160"),
                    ..Default::default()
                },
                StreamFormat {
                    height: 1440,
                    url: format!("http://{addr}/v1440"),
                    ..Default::default()
                },
                StreamFormat {
                    height: 1080,
                    url: format!("http://{addr}/v1080"),
                    ..Default::default()
                },
                StreamFormat {
                    height: 720,
                    url: format!("http://{addr}/v720"),
                    ..Default::default()
                },
                StreamFormat {
                    height: 360,
                    url: format!("http://{addr}/v360"),
                    ..Default::default()
                },
            ],
            audio: vec![
                StreamFormat {
                    mime: "audio/webm".into(),
                    bitrate: 160_000,
                    is_audio: true,
                    url: format!("http://{addr}/a_opus"),
                    ..Default::default()
                },
                StreamFormat {
                    mime: "audio/mp4".into(),
                    bitrate: 128_000,
                    is_audio: true,
                    url: format!("http://{addr}/a_aac"),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        client.probe_stream_info(&mut info, ANDROID_UA).await.unwrap();
        let heights: Vec<u32> = info.video.iter().map(|v| v.height).collect();
        assert_eq!(heights, vec![1440, 1080, 720, 360]);
        assert_eq!(info.audio.len(), 1);
        assert_eq!(info.audio[0].mime, "audio/mp4");
        server.await.unwrap();
    }

    #[test]
    fn classify_stream_reason_handles_multibyte_utf8_without_panicking() {
        let vi = "Nội dung này không có sẵn";
        let ja = "この動画は再生できません";
        let premiere = "LIVE_STREAM_OFFLINE:Premieres in 2 hours";

        assert_eq!(classify_stream_reason(vi), Some((3, vi.to_string())));
        assert_eq!(classify_stream_reason(ja), Some((3, ja.to_string())));
        assert_eq!(
            classify_stream_reason(premiere),
            Some((3, "Premieres in 2 hours".to_string()))
        );

        assert_eq!(
            select_user_stream_error(&[YtError::Playability {
                client: "WEB",
                reason: vi.into(),
            }]),
            vi
        );
        assert_eq!(
            select_user_stream_error(&[YtError::Playability {
                client: "WEB",
                reason: ja.into(),
            }]),
            ja
        );
        assert_eq!(
            select_user_stream_error(&[YtError::Playability {
                client: "WEB",
                reason: premiere.into(),
            }]),
            "Premieres in 2 hours"
        );
    }

    #[test]
    fn vietnamese_and_malay_multiword_languages_do_not_collide() {
        assert!(!audio_lang_matches("Tiếng Nhật", "Tiếng Anh"));
        assert!(!audio_lang_matches("Tiếng Thái", "Tiếng Ả Rập"));
        assert!(!audio_lang_matches("Bahasa Indonesia", "Bahasa Melayu"));
        assert!(!audio_lang_matches("Bahasa Jawa", "Bahasa Sunda"));
        assert!(audio_lang_matches("Tiếng Nhật", "ja"));
        assert!(audio_lang_matches("Tiếng Anh (gốc)", "en"));
        assert!(audio_lang_matches("Tiếng Tây Ban Nha", "es"));
        assert!(audio_lang_matches("Tiếng Nga", "ru"));
        assert!(audio_lang_matches("Bahasa Indonesia", "id"));
        assert!(audio_lang_matches("Bahasa Melayu", "ms"));

        let mk_audio = |lang: &str, bitrate: u64, default: bool| StreamFormat {
            itag: bitrate as u32,
            url: format!("https://example.com/{lang}"),
            mime: "audio/webm".into(),
            codecs: "opus".into(),
            bitrate,
            audio_language: Some(lang.into()),
            audio_default: default,
            is_audio: true,
            ..Default::default()
        };
        let info = StreamInfo {
            audio: vec![
                mk_audio("Tiếng Anh (gốc)", 160_000, true),
                mk_audio("Tiếng Nhật", 128_000, false),
                mk_audio("Tiếng Trung (Giản thể)", 160_000, false),
                mk_audio("Tiếng Trung (Phồn thể)", 128_000, false),
            ],
            ..Default::default()
        };

        let (_, picked_ja) = pick_formats(
            &info,
            &FormatPreferences {
                audio_lang: Some("Tiếng Nhật".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            picked_ja.and_then(|a| a.audio_language.as_deref()),
            Some("Tiếng Nhật")
        );

        let (_, picked_exact) = pick_formats(
            &info,
            &FormatPreferences {
                audio_lang: Some("tiếng trung (phồn thể)".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            picked_exact.and_then(|a| a.audio_language.as_deref()),
            Some("Tiếng Trung (Phồn thể)")
        );
    }

    #[tokio::test]
    async fn probe_stream_info_tries_same_height_codec_before_dropping_resolution() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = if req.contains("GET /v1080_av1 ") {
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/10\r\nContent-Length: 1\r\nConnection: close\r\n\r\na"
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let client = YtClient::new(Default::default()).unwrap();
        let mut info = StreamInfo {
            video: vec![
                StreamFormat {
                    height: 1080,
                    mime: "video/mp4".into(),
                    codecs: "av01.0.08M.08".into(),
                    url: format!("http://{addr}/v1080_av1"),
                    ..Default::default()
                },
                StreamFormat {
                    height: 1080,
                    mime: "video/mp4".into(),
                    codecs: "avc1.640028".into(),
                    url: format!("http://{addr}/v1080_h264"),
                    ..Default::default()
                },
                StreamFormat {
                    height: 720,
                    mime: "video/mp4".into(),
                    codecs: "av01.0.05M.08".into(),
                    url: format!("http://{addr}/v720_av1"),
                    ..Default::default()
                },
                StreamFormat {
                    height: 720,
                    mime: "video/mp4".into(),
                    codecs: "avc1.4d401f".into(),
                    url: format!("http://{addr}/v720_h264"),
                    ..Default::default()
                },
            ],
            audio: vec![StreamFormat {
                mime: "audio/mp4".into(),
                codecs: "mp4a.40.2".into(),
                bitrate: 128_000,
                is_audio: true,
                url: format!("http://{addr}/a128"),
                ..Default::default()
            }],
            ..Default::default()
        };

        client.probe_stream_info(&mut info, ANDROID_UA).await.unwrap();
        let urls: Vec<&str> = info.video.iter().map(|v| v.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                format!("http://{addr}/v1080_h264"),
                format!("http://{addr}/v720_h264"),
            ]
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn probe_audio_formats_preserves_intermediate_bitrates_and_languages() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = if req.contains("GET /a256_ec3 ") || req.contains("GET /a160_opus ") {
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/10\r\nContent-Length: 1\r\nConnection: close\r\n\r\na"
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let client = YtClient::new(Default::default()).unwrap();
        let mut info = StreamInfo {
            audio: vec![
                StreamFormat {
                    mime: "audio/mp4".into(),
                    codecs: "ec-3".into(),
                    bitrate: 256_000,
                    audio_language: Some("English".into()),
                    is_audio: true,
                    url: format!("http://{addr}/a256_ec3"),
                    ..Default::default()
                },
                StreamFormat {
                    mime: "audio/webm".into(),
                    codecs: "opus".into(),
                    bitrate: 160_000,
                    audio_language: Some("English".into()),
                    is_audio: true,
                    url: format!("http://{addr}/a160_opus"),
                    ..Default::default()
                },
                StreamFormat {
                    mime: "audio/mp4".into(),
                    codecs: "mp4a.40.2".into(),
                    bitrate: 128_000,
                    audio_language: Some("English".into()),
                    is_audio: true,
                    url: format!("http://{addr}/a128_en"),
                    ..Default::default()
                },
                StreamFormat {
                    mime: "audio/mp4".into(),
                    codecs: "mp4a.40.2".into(),
                    bitrate: 128_000,
                    audio_language: Some("Tiếng Việt".into()),
                    is_audio: true,
                    url: format!("http://{addr}/a128_vi"),
                    ..Default::default()
                },
                StreamFormat {
                    mime: "audio/mp4".into(),
                    codecs: "mp4a.40.5".into(),
                    bitrate: 48_000,
                    audio_language: Some("English".into()),
                    is_audio: true,
                    url: format!("http://{addr}/a48_en"),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        client.probe_audio_formats(&mut info, ANDROID_UA).await.unwrap();
        let remaining: Vec<(&str, u64)> = info
            .audio
            .iter()
            .map(|a| (a.audio_language.as_deref().unwrap_or(""), a.bitrate))
            .collect();
        assert_eq!(
            remaining,
            vec![("English", 128_000), ("Tiếng Việt", 128_000), ("English", 48_000)]
        );
        server.await.unwrap();
    }

    #[test]
    fn extract_first_hls_segment_uri_handles_absolute_relative_and_map() {
        let base = "https://manifest.googlevideo.com/api/manifest/hls_playlist/index.m3u8";
        let abs_pl = "#EXTM3U\n#EXTINF:5.0,\nhttps://rr1---sn-a.googlevideo.com/seg0.ts\n";
        assert_eq!(
            extract_first_hls_segment_uri(abs_pl, base).as_deref(),
            Some("https://rr1---sn-a.googlevideo.com/seg0.ts")
        );

        let rel_pl = "#EXTM3U\n#EXTINF:5.0,\nseg_000.ts\n";
        assert_eq!(
            extract_first_hls_segment_uri(rel_pl, base).as_deref(),
            Some("https://manifest.googlevideo.com/api/manifest/hls_playlist/seg_000.ts")
        );

        let map_only = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n";
        assert_eq!(
            extract_first_hls_segment_uri(map_only, base).as_deref(),
            Some("https://manifest.googlevideo.com/api/manifest/hls_playlist/init.mp4")
        );
    }

    #[tokio::test]
    async fn fetch_hls_variants_rejects_403_segment_and_accepts_200_or_405_fallback() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..8 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let line = req.lines().next().unwrap_or("");
                let resp = if line.starts_with("GET /master_bad.m3u8 ") {
                    let body = format!(
                        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1920x1080,CODECS=\"avc1.640028\"\nhttp://{addr}/sub_bad.m3u8\n"
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else if line.starts_with("GET /sub_bad.m3u8 ") {
                    let body = format!("#EXTM3U\n#EXTINF:5.0,\nhttp://{addr}/seg_bad.ts\n");
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else if line.starts_with("HEAD /seg_bad.ts ") {
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                } else if line.starts_with("GET /master_ok.m3u8 ") {
                    let body = format!(
                        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1920x1080,CODECS=\"avc1.640028\"\nhttp://{addr}/sub_ok.m3u8\n"
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else if line.starts_with("GET /sub_ok.m3u8 ") {
                    let body = format!("#EXTM3U\n#EXTINF:5.0,\nhttp://{addr}/seg_405.ts\n");
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else if line.starts_with("HEAD /seg_405.ts ") {
                    "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                } else if line.starts_with("GET /seg_405.ts ") {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/10\r\nContent-Length: 1\r\nConnection: close\r\n\r\na"
                        .to_string()
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
                if line.starts_with("GET /seg_405.ts ") {
                    break;
                }
            }
        });

        let client = YtClient::new(Default::default()).unwrap();
        let err = client
            .fetch_hls_variants(&format!("http://{addr}/master_bad.m3u8"), WEB_SAFARI_UA)
            .await
            .unwrap_err();
        assert!(
            matches!(err, YtError::HttpStatus { status: 403, .. }),
            "expected 403, got {err:?}"
        );

        let (_, _, video, _) = client
            .fetch_hls_variants(&format!("http://{addr}/master_ok.m3u8"), VISION_UA)
            .await
            .unwrap();
        assert_eq!(video.len(), 1);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn probe_stream_url_with_len_rejects_midstream_403_even_when_byte_zero_is_206() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let is_byte_zero = req.lines().any(|l| {
                    l.to_ascii_lowercase().starts_with("range:") && l.contains("bytes=0-0")
                });
                let resp = if req.starts_with("GET /good ") {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 5000000-5000000/10000000\r\nContent-Length: 1\r\nConnection: close\r\n\r\na"
                } else if is_byte_zero {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/10000000\r\nContent-Length: 1\r\nConnection: close\r\n\r\na"
                } else {
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let client = YtClient::new(Default::default()).unwrap();
        let gated_url = format!("http://{addr}/gated");
        // Known content_length probes midpoint directly in 1 request and catches 403.
        let err1 = client
            .probe_stream_url_with_len(&gated_url, ANDROID_UA, Some(10_000_000))
            .await
            .unwrap_err();
        assert!(matches!(err1, YtError::HttpStatus { status: 403, .. }));

        // Unknown content_length probes 0-0 (gets Content-Range total=10MB), then midpoint -> 403.
        let err2 = client
            .probe_stream_url_with_len(&gated_url, ANDROID_UA, None)
            .await
            .unwrap_err();
        assert!(matches!(err2, YtError::HttpStatus { status: 403, .. }));

        // Working mid-stream range succeeds.
        client
            .probe_stream_url_with_len(&format!("http://{addr}/good"), ANDROID_UA, Some(10_000_000))
            .await
            .unwrap();
        server.await.unwrap();
    }

    #[test]
    fn invalidate_stream_clears_stale_visitor_caches_and_bounds_ttls() {
        assert!(VISITOR_CACHE_TTL <= Duration::from_secs(10 * 60));
        assert!(STREAM_CACHE_TTL <= Duration::from_secs(20 * 60));
        let client = YtClient::new(Default::default()).unwrap();
        *client.inner.visitor_cache.lock() =
            Some(("stale_vd".into(), Instant::now(), client.network_epoch()));
        *client.inner.ios_visitor.lock() = "stale_ios_vd".into();
        client.cache_put_stream("abc12345678", &StreamInfo::default());
        client.invalidate_stream("abc12345678");
        assert!(client.inner.visitor_cache.lock().is_none());
        assert!(client.inner.ios_visitor.lock().is_empty());
        assert!(client.cache_get_stream("abc12345678").is_none());
    }

    #[test]
    fn quality_class_zero_hdr_profiles_and_hls_video_range() {
        assert_eq!(quality_class(0, 0), 0);
        assert_eq!(quality_class(1080, 1920), 1080);
        assert_eq!(quality_class(2160, 3840), 2160);

        assert!(is_hdr_codecs("dvh1.05.06"));
        assert!(is_hdr_codecs("hvc1.2.4.L153.B0"));
        assert!(is_hdr_codecs("av01.0.12M.10.0.110.09.16.09.0"));
        assert!(is_hdr_codecs("av01.0.12M.10.0.110.09.18.09.0"));
        assert!(is_hdr_codecs("av01.0.12M.10"));
        assert!(!is_hdr_codecs("av01.0.12M.10.0.110.01.01.01.0"));

        let master = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=20000000,CODECS=\"avc1.640033\",RESOLUTION=3840x2160,FRAME-RATE=60,VIDEO-RANGE=PQ
hdr.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=12000000,CODECS=\"vp09.00.50.08\",RESOLUTION=3840x2160,FRAME-RATE=60,VIDEO-RANGE=SDR
sdr.m3u8
";
        let (video, _) = parse_hls_master(master);
        assert_eq!(video.len(), 1);
        assert_eq!(video[0].url, "sdr.m3u8");
        assert_eq!(video[0].width, 3840);
        assert_eq!(video[0].height, 2160);
    }
}
