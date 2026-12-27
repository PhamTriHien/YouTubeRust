use bytes::Bytes;
use futures_util::StreamExt;
use parking_lot::RwLock;
use reqwest::StatusCode;
use reqwest::header::{
    ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, COOKIE, HeaderMap, HeaderName,
    RANGE, USER_AGENT,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::io::SeekFrom;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use url::Url;
use yt_core::{IpFamily, StreamHttpClients, extract_url_ip_family, stream_user_agent};

const FIRST_CHUNK: u64 = 512 << 10;
const CHUNK: u64 = 2 << 20;
const LOCAL_FILE_CHUNK: usize = 256 * 1024;
const MAX_REGISTRY_ENTRIES: usize = 16_000;
const MAX_LONG_LIVED_REMOTE: usize = 256;
const HLS_MANIFEST_CACHE_MAX: usize = 8;
const HLS_MANIFEST_CACHE_TTL: Duration = Duration::from_secs(60);
const PINNED_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PINNED_FAILOVER_THRESHOLD: u32 = 2;
const MAX_RETRIES: u64 = 5;
const RETRY_BASE_MS: u64 = 300;
const MAX_RETRY_ELAPSED: Duration = Duration::from_secs(10);
const MAX_STALLS: usize = 5;
const REQUEST_HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const KEEP_ALIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_KEEP_ALIVE_REQUESTS: usize = 128;
const MAX_HEADER_LINES: usize = 128;

#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("stream proxy I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Clone)]
enum StreamEntry {
    Hls {
        url: Arc<str>,
        ua: &'static str,
    },
    Pass {
        url: Arc<str>,
        ua: &'static str,
    },
    Stream {
        url: String,
        len: Option<u64>,
        mime: String,
        ua: &'static str,
    },
    Caption {
        url: String,
    },
    LocalFile {
        path: PathBuf,
        mime: String,
    },
    LocalDir {
        dir: PathBuf,
    },
}

struct PassEntry {
    url: Arc<str>,
    ua: &'static str,
    last_used: AtomicU64,
}

struct Registry {
    next_id: u64,
    touch_seq: AtomicU64,
    long_lived: HashMap<u64, StreamEntry>,
    long_lived_seq: HashMap<u64, AtomicU64>,
    hls_by_url: HashMap<Arc<str>, u64>,
    hls_manifest_cache: HashMap<u64, (String, String, Instant)>,
    local_file_by_key: HashMap<(PathBuf, String), u64>,
    local_dir_by_path: HashMap<PathBuf, u64>,
    pass: HashMap<u64, PassEntry>,
    pass_by_url: HashMap<Arc<str>, u64>,
}

impl Registry {
    fn new() -> Self {
        Self {
            next_id: 0,
            touch_seq: AtomicU64::new(0),
            long_lived: HashMap::new(),
            long_lived_seq: HashMap::new(),
            hls_by_url: HashMap::new(),
            hls_manifest_cache: HashMap::new(),
            local_file_by_key: HashMap::new(),
            local_dir_by_path: HashMap::new(),
            pass: HashMap::new(),
            pass_by_url: HashMap::new(),
        }
    }

    fn next_touch(&self) -> u64 {
        self.touch_seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
    }

    fn set_hls_manifest(&mut self, id: u64, resolved_url: String, text: String) {
        self.hls_manifest_cache
            .retain(|_, (_, _, ts)| ts.elapsed() < HLS_MANIFEST_CACHE_TTL);
        if self.hls_manifest_cache.len() >= HLS_MANIFEST_CACHE_MAX
            && !self.hls_manifest_cache.contains_key(&id)
            && let Some(oldest_id) = self
                .hls_manifest_cache
                .iter()
                .min_by_key(|(_, (_, _, ts))| *ts)
                .map(|(&k, _)| k)
        {
            self.hls_manifest_cache.remove(&oldest_id);
        }
        self.hls_manifest_cache
            .insert(id, (resolved_url, text, Instant::now()));
    }

    fn evict_long_lived_remote_if_needed(&mut self) {
        if self.long_lived_seq.len() < MAX_LONG_LIVED_REMOTE {
            return;
        }
        let mut oldest: Vec<(u64, u64)> = self
            .long_lived_seq
            .iter()
            .map(|(&id, seq)| (id, seq.load(Ordering::Relaxed)))
            .collect();
        oldest.sort_unstable_by_key(|&(_, seq)| seq);
        let remove_count = oldest.len() / 2;
        for (id, _) in oldest.into_iter().take(remove_count) {
            self.long_lived_seq.remove(&id);
            self.hls_manifest_cache.remove(&id);
            if let Some(removed) = self.long_lived.remove(&id)
                && let StreamEntry::Hls { url, .. } = removed
                && self.hls_by_url.get(&url).copied() == Some(id)
            {
                self.hls_by_url.remove(&url);
            }
        }
    }

    fn insert_pass(&mut self, url: Arc<str>, ua: &'static str) -> u64 {
        let seq = self.next_touch();
        if let Some(&existing_id) = self.pass_by_url.get(&url)
            && let Some(entry) = self.pass.get_mut(&existing_id)
        {
            entry.ua = ua;
            entry.last_used.store(seq, Ordering::Relaxed);
            return existing_id;
        }
        if self.pass.len() >= MAX_REGISTRY_ENTRIES {
            let mut oldest: Vec<(u64, u64)> = self
                .pass
                .iter()
                .map(|(&id, entry)| (id, entry.last_used.load(Ordering::Relaxed)))
                .collect();
            oldest.sort_unstable_by_key(|&(_, last_used)| last_used);
            let remove_count = (oldest.len() / 4).max(1);
            for (id, _) in oldest.into_iter().take(remove_count) {
                if let Some(entry) = self.pass.remove(&id) {
                    self.pass_by_url.remove(&entry.url);
                }
            }
        }
        self.next_id += 1;
        let id = self.next_id;
        self.pass.insert(
            id,
            PassEntry {
                url: Arc::clone(&url),
                ua,
                last_used: AtomicU64::new(seq),
            },
        );
        self.pass_by_url.insert(url, id);
        id
    }

    fn register_pass_batch(&mut self, items: &[(String, &'static str)]) -> Vec<u64> {
        items
            .iter()
            .map(|(url, ua)| self.insert_pass(Arc::from(url.as_str()), ua))
            .collect()
    }

    fn insert(&mut self, entry: StreamEntry) -> u64 {
        match entry {
            StreamEntry::Pass { url, ua } => self.insert_pass(url, ua),
            StreamEntry::Hls { url, ua } => {
                let seq = self.next_touch();
                if let Some(&existing_id) = self.hls_by_url.get(&url)
                    && let Some(slot) = self.long_lived.get_mut(&existing_id)
                {
                    if let StreamEntry::Hls {
                        ua: existing_ua, ..
                    } = slot
                    {
                        *existing_ua = ua;
                    }
                    if let Some(last_used) = self.long_lived_seq.get(&existing_id) {
                        last_used.store(seq, Ordering::Relaxed);
                    } else {
                        self.long_lived_seq.insert(existing_id, AtomicU64::new(seq));
                    }
                    return existing_id;
                }
                self.evict_long_lived_remote_if_needed();
                self.next_id += 1;
                let id = self.next_id;
                self.long_lived.insert(
                    id,
                    StreamEntry::Hls {
                        url: Arc::clone(&url),
                        ua,
                    },
                );
                self.long_lived_seq.insert(id, AtomicU64::new(seq));
                self.hls_by_url.insert(url, id);
                id
            }
            StreamEntry::LocalFile { path, mime } => {
                let key = (path.clone(), mime.clone());
                if let Some(&existing_id) = self.local_file_by_key.get(&key)
                    && self.long_lived.contains_key(&existing_id)
                {
                    return existing_id;
                }
                self.next_id += 1;
                let id = self.next_id;
                self.long_lived
                    .insert(id, StreamEntry::LocalFile { path, mime });
                self.local_file_by_key.insert(key, id);
                id
            }
            StreamEntry::LocalDir { dir } => {
                if let Some(&existing_id) = self.local_dir_by_path.get(&dir)
                    && self.long_lived.contains_key(&existing_id)
                {
                    return existing_id;
                }
                self.next_id += 1;
                let id = self.next_id;
                self.long_lived
                    .insert(id, StreamEntry::LocalDir { dir: dir.clone() });
                self.local_dir_by_path.insert(dir, id);
                id
            }
            other => {
                self.evict_long_lived_remote_if_needed();
                let seq = self.next_touch();
                self.next_id += 1;
                let id = self.next_id;
                self.long_lived.insert(id, other);
                self.long_lived_seq.insert(id, AtomicU64::new(seq));
                id
            }
        }
    }

    fn get(&self, id: u64) -> Option<StreamEntry> {
        if let Some(entry) = self.long_lived.get(&id) {
            if let Some(last_used) = self.long_lived_seq.get(&id) {
                last_used.store(self.next_touch(), Ordering::Relaxed);
            }
            return Some(entry.clone());
        }
        self.pass.get(&id).map(|entry| {
            entry.last_used.store(self.next_touch(), Ordering::Relaxed);
            StreamEntry::Pass {
                url: Arc::clone(&entry.url),
                ua: entry.ua,
            }
        })
    }
}

pub struct StreamProxy {
    port: u16,
    http: RwLock<StreamHttpClients>,
    caption_cookie: RwLock<Option<String>>,
    pinned_v4_failures: AtomicU32,
    pinned_v6_failures: AtomicU32,
    hls_js_bytes: &'static [u8],
    style_css_bytes: &'static [u8],
    registry: RwLock<Registry>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HlsRewriteOptions {
    pub pin_single: bool,
    pub allow_hevc: bool,
    pub strict_codec: bool,
}

#[allow(clippy::too_many_arguments)]
impl StreamProxy {
    pub async fn start(
        http: reqwest::Client,
        hls_js_bytes: &'static [u8],
    ) -> Result<Arc<Self>, ProxyError> {
        Self::start_with_clients(StreamHttpClients::single(http), hls_js_bytes).await
    }

    pub async fn start_with_clients(
        clients: StreamHttpClients,
        hls_js_bytes: &'static [u8],
    ) -> Result<Arc<Self>, ProxyError> {
        Self::start_with_assets(clients, hls_js_bytes, b"").await
    }

    pub async fn start_with_assets(
        clients: StreamHttpClients,
        hls_js: &'static [u8],
        style_css: &'static [u8],
    ) -> Result<Arc<Self>, ProxyError> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let proxy = Arc::new(Self {
            port,
            http: RwLock::new(clients),
            caption_cookie: RwLock::new(None),
            pinned_v4_failures: AtomicU32::new(0),
            pinned_v6_failures: AtomicU32::new(0),
            hls_js_bytes: hls_js,
            style_css_bytes: style_css,
            registry: RwLock::new(Registry::new()),
        });

        let accept_proxy = Arc::clone(&proxy);
        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let conn_proxy = Arc::clone(&accept_proxy);
                        tokio::spawn(async move {
                            if let Err(err) = serve_connection(stream, conn_proxy).await {
                                tracing::debug!(error = %err, "proxy connection error");
                            }
                        });
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "proxy accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        });

        Ok(proxy)
    }

    pub fn update_http_client(&self, http: reqwest::Client) {
        self.update_http_clients(StreamHttpClients::single(http));
    }

    pub fn update_http_clients(&self, clients: StreamHttpClients) {
        *self.http.write() = clients;
        self.reset_pinned_family_health();
    }

    pub fn set_caption_cookie(&self, cookie: Option<String>) {
        let cleaned = cookie
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty());
        *self.caption_cookie.write() = cleaned;
    }

    pub fn clear_remote_entries(&self) {
        self.reset_pinned_family_health();
        let mut reg = self.registry.write();
        reg.long_lived.retain(|_, entry| {
            matches!(
                entry,
                StreamEntry::LocalFile { .. } | StreamEntry::LocalDir { .. }
            )
        });
        reg.long_lived_seq.clear();
        reg.hls_by_url.clear();
        reg.hls_manifest_cache.clear();
        reg.pass.clear();
        reg.pass_by_url.clear();
        reg.pass.shrink_to(256);
        reg.pass_by_url.shrink_to(256);
        reg.long_lived.shrink_to(32);
        reg.long_lived_seq.shrink_to(32);
        reg.hls_by_url.shrink_to(32);
        reg.hls_manifest_cache.shrink_to(32);
    }

    fn reset_pinned_family_health(&self) {
        self.pinned_v4_failures.store(0, Ordering::Relaxed);
        self.pinned_v6_failures.store(0, Ordering::Relaxed);
    }

    fn pinned_family_counter(&self, family: Option<IpFamily>) -> Option<&AtomicU32> {
        match family {
            Some(IpFamily::V4) => Some(&self.pinned_v4_failures),
            Some(IpFamily::V6) => Some(&self.pinned_v6_failures),
            None => None,
        }
    }

    fn is_pinned_family_bypassed(&self, family: Option<IpFamily>) -> bool {
        self.pinned_family_counter(family)
            .is_some_and(|c| c.load(Ordering::Relaxed) >= PINNED_FAILOVER_THRESHOLD)
    }

    fn record_pinned_success(&self, family: Option<IpFamily>) {
        if let Some(c) = self.pinned_family_counter(family) {
            c.store(0, Ordering::Relaxed);
        }
    }

    fn record_pinned_failure(&self, family: Option<IpFamily>) -> u32 {
        self.pinned_family_counter(family)
            .map_or(0, |c| c.fetch_add(1, Ordering::Relaxed).saturating_add(1))
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn hls_js_url(&self) -> String {
        format!("http://127.0.0.1:{}/assets/hls.min.js", self.port)
    }

    pub fn style_css_url(&self) -> String {
        format!("http://127.0.0.1:{}/assets/style.css", self.port)
    }

    pub fn register_hls(
        &self,
        url: &str,
        max_height: u32,
        audio: Option<&str>,
        codec_pref: &str,
    ) -> String {
        self.register_hls_with_ua(url, max_height, audio, codec_pref, stream_user_agent(url))
    }

    pub fn register_hls_with_ua(
        &self,
        url: &str,
        max_height: u32,
        audio: Option<&str>,
        codec_pref: &str,
        ua: &'static str,
    ) -> String {
        self.register_hls_with_options(url, max_height, audio, codec_pref, false, ua)
    }

    pub fn register_hls_with_options(
        &self,
        url: &str,
        max_height: u32,
        audio: Option<&str>,
        codec_pref: &str,
        audio_only: bool,
        ua: &'static str,
    ) -> String {
        self.register_hls_with_options_and_manifest(
            url,
            max_height,
            audio,
            codec_pref,
            audio_only,
            ua,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn register_hls_with_options_and_manifest(
        &self,
        url: &str,
        max_height: u32,
        audio: Option<&str>,
        codec_pref: &str,
        audio_only: bool,
        ua: &'static str,
        manifest: Option<(String, String)>,
    ) -> String {
        self.register_hls_with_full_options(
            url,
            max_height,
            audio,
            codec_pref,
            audio_only,
            ua,
            manifest,
            HlsRewriteOptions::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn register_hls_with_full_options(
        &self,
        url: &str,
        max_height: u32,
        audio: Option<&str>,
        codec_pref: &str,
        audio_only: bool,
        ua: &'static str,
        manifest: Option<(String, String)>,
        opts: HlsRewriteOptions,
    ) -> String {
        let id = {
            let mut reg = self.registry.write();
            let id = reg.insert(StreamEntry::Hls {
                url: Arc::from(url),
                ua,
            });
            if let Some((resolved_url, text)) = manifest {
                reg.set_hls_manifest(id, resolved_url, text);
            }
            id
        };
        let mut local = Url::parse(&format!("http://127.0.0.1:{}/h/{id}", self.port))
            .expect("valid loopback proxy URL");
        {
            let mut qp = local.query_pairs_mut();
            qp.append_pair("max", &max_height.to_string());
            qp.append_pair("codec", codec_pref);
            if let Some(audio) = audio {
                qp.append_pair("audio", audio);
            }
            if audio_only {
                qp.append_pair("audio_only", "1");
            }
            if opts.pin_single {
                qp.append_pair("pin", "1");
            }
            if opts.allow_hevc {
                qp.append_pair("hevc", "1");
            }
            if opts.strict_codec {
                qp.append_pair("strict_codec", "1");
            }
        }
        local.into()
    }

    fn get_cached_hls_manifest(&self, id: u64) -> Option<(Url, String)> {
        let expired = {
            let reg = self.registry.read();
            let (resolved, text, ts) = reg.hls_manifest_cache.get(&id)?;
            if ts.elapsed() < HLS_MANIFEST_CACHE_TTL {
                let parsed = Url::parse(resolved).ok()?;
                return Some((parsed, text.clone()));
            }
            true
        };
        if expired {
            let mut reg = self.registry.write();
            if reg
                .hls_manifest_cache
                .get(&id)
                .is_some_and(|(_, _, ts)| ts.elapsed() >= HLS_MANIFEST_CACHE_TTL)
            {
                reg.hls_manifest_cache.remove(&id);
            }
        }
        None
    }

    pub fn register_stream(&self, url: &str, len: Option<u64>, mime: &str) -> String {
        self.register_stream_with_ua(url, len, mime, stream_user_agent(url))
    }

    pub fn register_stream_with_ua(
        &self,
        url: &str,
        len: Option<u64>,
        mime: &str,
        ua: &'static str,
    ) -> String {
        if !url.contains("googlevideo.com") {
            return url.to_string();
        }
        let id = self.insert_entry(StreamEntry::Stream {
            url: url.to_string(),
            len,
            mime: mime.to_string(),
            ua,
        });
        format!("http://127.0.0.1:{}/s/{id}", self.port)
    }

    pub fn register_caption(&self, url: &str) -> String {
        let id = self.insert_entry(StreamEntry::Caption {
            url: url.to_string(),
        });
        format!("http://127.0.0.1:{}/c/{id}", self.port)
    }

    pub fn register_pass(&self, url: &str) -> String {
        self.register_pass_with_ua(url, stream_user_agent(url))
    }

    pub fn register_pass_with_ua(&self, url: &str, ua: &'static str) -> String {
        let id = self.insert_entry(StreamEntry::Pass {
            url: Arc::from(url),
            ua,
        });
        format!("http://127.0.0.1:{}/p/{id}", self.port)
    }

    pub fn register_local_file(&self, path: PathBuf, mime: &str) -> String {
        let resolved_mime = if mime.trim().is_empty() {
            offline_mime(&path).to_string()
        } else {
            mime.to_string()
        };
        let id = self.insert_entry(StreamEntry::LocalFile {
            path,
            mime: resolved_mime,
        });
        format!("http://127.0.0.1:{}/local/{id}", self.port)
    }

    pub fn register_offline_hls(&self, dir: PathBuf) -> String {
        let id = self.insert_entry(StreamEntry::LocalDir { dir });
        format!("http://127.0.0.1:{}/offline/{id}/master.m3u8", self.port)
    }

    fn http_clients(&self) -> StreamHttpClients {
        self.http.read().clone()
    }

    fn insert_entry(&self, entry: StreamEntry) -> u64 {
        self.registry.write().insert(entry)
    }

    fn get_entry(&self, id: u64) -> Option<StreamEntry> {
        self.registry.read().get(id)
    }

    fn set_stream_len(&self, id: u64, total: u64) {
        if let Some(StreamEntry::Stream { len, .. }) = self.registry.write().long_lived.get_mut(&id)
        {
            *len = Some(total);
        }
    }

    fn register_sub_playlist_with_ua(&self, url: &str, ua: &'static str) -> String {
        let id = self.insert_entry(StreamEntry::Hls {
            url: Arc::from(url),
            ua,
        });
        format!("http://127.0.0.1:{}/h/{id}?max=0", self.port)
    }

    fn rewrite_media_line(&self, line: &str, base_url: Option<&Url>, ua: &'static str) -> String {
        rewrite_uri_attr(line, |u| {
            let resolved = resolve_uri(base_url, u);
            self.register_sub_playlist_with_ua(&resolved, ua)
        })
        .unwrap_or_else(|| line.to_string())
    }

    #[cfg(test)]
    fn rewrite_master(
        &self,
        text: &str,
        max_height: u32,
        audio_name: Option<&str>,
        codec_pref: &str,
        base_url: Option<&Url>,
        ua: &'static str,
    ) -> String {
        self.rewrite_master_with_options(
            text,
            max_height,
            audio_name,
            codec_pref,
            false,
            base_url,
            ua,
            HlsRewriteOptions::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn rewrite_master_with_options(
        &self,
        text: &str,
        max_height: u32,
        audio_name: Option<&str>,
        codec_pref: &str,
        audio_only: bool,
        base_url: Option<&Url>,
        ua: &'static str,
        opts: HlsRewriteOptions,
    ) -> String {
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let mut header = Vec::new();
        let mut medias = Vec::new();
        let mut variants: Vec<(&str, &str)> = Vec::new();
        let mut i = 0;
        while i < lines.len() {
            let l = lines[i];
            if l.starts_with("#EXT-X-STREAM-INF") {
                if let Some(&u) = lines.get(i + 1).filter(|u| !u.starts_with('#')) {
                    variants.push((l, u));
                    i += 2;
                    continue;
                }
            } else if l.starts_with("#EXT-X-MEDIA") {
                medias.push(l);
            } else if l.starts_with("#EXT-X-I-FRAME-STREAM-INF") || !l.starts_with('#') {
            } else {
                header.push(l);
            }
            i += 1;
        }

        let class = |l: &str| -> u32 {
            hls_attr(l, "RESOLUTION")
                .and_then(|r| {
                    r.split_once('x').and_then(|(w, h)| {
                        Some(yt_core::quality_class(w.parse().ok()?, h.parse().ok()?))
                    })
                })
                .unwrap_or(0)
        };
        let pref = yt_core::normalize_codec_pref(codec_pref);
        let codec_kind = |l: &str| -> &'static str {
            let c = hls_attr(l, "CODECS")
                .unwrap_or_default()
                .to_ascii_lowercase();
            if c.contains("av01") {
                "av1"
            } else if c.contains("vp09") || c.contains("vp9") {
                "vp9"
            } else if c.contains("avc1") || c.contains("avc3") || c.is_empty() {
                "h264"
            } else if c.contains("hvc1")
                || c.contains("hev1")
                || c.contains("dvh1")
                || c.contains("dvhe")
            {
                "hevc"
            } else {
                "other"
            }
        };
        let is_playable = |l: &str| -> bool {
            let kind = codec_kind(l);
            matches!(kind, "av1" | "vp9" | "h264")
                || ((opts.allow_hevc || pref == "hevc") && kind == "hevc")
        };
        let codec_rank = |l: &str| -> u32 {
            let kind = codec_kind(l);
            match (pref, kind) {
                ("av1", "av1") | ("vp9", "vp9") | ("h264", "h264") | ("hevc", "hevc") => 4,
                (_, "vp9") => 3,
                (_, "h264") => 2,
                (_, "av1") => 1,
                _ => 0,
            }
        };
        let is_sdr = |l: &str| -> bool {
            let codecs = hls_attr(l, "CODECS").unwrap_or_default();
            let video_range = hls_attr(l, "VIDEO-RANGE")
                .unwrap_or_default()
                .to_ascii_uppercase();
            !yt_core::is_hdr_codecs(&codecs) && !matches!(video_range.as_str(), "PQ" | "HLG")
        };
        let fps = |l: &str| -> u32 {
            hls_attr(l, "FRAME-RATE")
                .and_then(|f| f.parse::<f64>().ok())
                .map(|f| f.max(0.0).round() as u32)
                .unwrap_or(0)
        };
        let bw = |l: &str| -> u64 {
            hls_attr(l, "BANDWIDTH")
                .and_then(|b| b.parse::<u64>().ok())
                .unwrap_or(0)
        };

        let requested_audio = audio_name.map(str::trim).filter(|s| !s.is_empty());
        let matching_audio_groups: Option<HashSet<String>> = requested_audio.map(|want| {
            medias
                .iter()
                .copied()
                .filter(|m| {
                    hls_attr(m, "TYPE").as_deref() == Some("AUDIO")
                        && audio_media_matches_name(m, want)
                })
                .filter_map(|m| hls_attr(m, "GROUP-ID"))
                .collect()
        });
        let matches_requested_audio = |l: &str| -> bool {
            match &matching_audio_groups {
                Some(groups) => hls_attr(l, "AUDIO")
                    .as_ref()
                    .is_some_and(|g| groups.contains(g)),
                None => true,
            }
        };

        let fits: Vec<(&str, &str)> = variants
            .iter()
            .copied()
            .filter(|(l, _)| max_height == 0 || class(l) <= max_height)
            .collect();
        let chosen: Vec<(&str, &str)> = if audio_only || fits.is_empty() {
            variants
                .iter()
                .copied()
                .min_by_key(|(l, _)| (
                    !is_playable(l),
                    !matches_requested_audio(l),
                    class(l),
                    bw(l),
                ))
                .into_iter()
                .collect()
        } else {
            let playable: Vec<(&str, &str)> = if fits.iter().any(|(l, _)| is_playable(l)) {
                fits.iter().copied().filter(|(l, _)| is_playable(l)).collect()
            } else {
                fits.clone()
            };
            let codec_filtered: Vec<(&str, &str)> = if pref == "h264" {
                let playable_top = playable.iter().map(|(l, _)| class(l)).max().unwrap_or(0);
                let h264_only: Vec<(&str, &str)> = playable
                    .iter()
                    .copied()
                    .filter(|(l, _)| codec_kind(l) == "h264")
                    .collect();
                let h264_top = h264_only.iter().map(|(l, _)| class(l)).max().unwrap_or(0);
                if !h264_only.is_empty()
                    && (opts.strict_codec || max_height == 0 || h264_top >= playable_top)
                {
                    h264_only
                } else {
                    playable
                }
            } else {
                playable
            };
            let candidates: Vec<(&str, &str)> = if matching_audio_groups.is_some() {
                let codec_top = codec_filtered
                    .iter()
                    .map(|(l, _)| class(l))
                    .max()
                    .unwrap_or(0);
                let audio_matched: Vec<(&str, &str)> = codec_filtered
                    .iter()
                    .copied()
                    .filter(|(l, _)| matches_requested_audio(l))
                    .collect();
                let audio_top = audio_matched
                    .iter()
                    .map(|(l, _)| class(l))
                    .max()
                    .unwrap_or(0);
                if !audio_matched.is_empty() && audio_top >= codec_top {
                    audio_matched
                } else {
                    codec_filtered
                }
            } else {
                codec_filtered
            };

            let explicit_codec = !pref.is_empty();
            let base_rank = |l: &str| {
                let (primary, secondary) = if explicit_codec {
                    (codec_rank(l), fps(l))
                } else {
                    (fps(l), codec_rank(l))
                };
                (is_playable(l), is_sdr(l), primary, secondary, bw(l))
            };
            let top_height = candidates.iter().map(|(l, _)| class(l)).max().unwrap_or(0);
            let top_codec = candidates
                .iter()
                .copied()
                .filter(|(l, _)| class(l) == top_height)
                .max_by_key(|(l, _)| base_rank(l))
                .map(|(l, _)| codec_kind(l));
            let rung_rank = |l: &str| {
                let same_family = top_codec.is_some_and(|tc| codec_kind(l) == tc);
                let (primary, secondary) = if explicit_codec {
                    (codec_rank(l), fps(l))
                } else {
                    (fps(l), codec_rank(l))
                };
                (is_playable(l), is_sdr(l), same_family, primary, secondary, bw(l))
            };

            let mut best_by_height: BTreeMap<u32, (&str, &str)> = BTreeMap::new();
            for &(l, u) in &candidates {
                let h = class(l);
                let replace = match best_by_height.get(&h) {
                    None => true,
                    Some(&(cur_l, _)) => rung_rank(l) > rung_rank(cur_l),
                };
                if replace {
                    best_by_height.insert(h, (l, u));
                }
            }
            if opts.pin_single {
                best_by_height
                    .into_values()
                    .next_back()
                    .into_iter()
                    .collect()
            } else {
                best_by_height.into_values().rev().collect()
            }
        };

        if chosen.is_empty() {
            return self.rewrite_playlist(text, max_height, base_url, ua);
        }

        let mut out = String::new();
        for h in header {
            out.push_str(h);
            out.push('\n');
        }

        let mut seen_audio_groups: HashSet<String> = HashSet::new();
        let mut emitted_audio_groups: HashSet<String> = HashSet::new();
        for &(inf, _) in &chosen {
            if let Some(group) = hls_attr(inf, "AUDIO")
                && seen_audio_groups.insert(group.clone())
            {
                let in_group: Vec<&str> = medias
                    .iter()
                    .copied()
                    .filter(|m| {
                        hls_attr(m, "TYPE").as_deref() == Some("AUDIO")
                            && hls_attr(m, "GROUP-ID").as_deref() == Some(group.as_str())
                    })
                    .collect();
                if let Some(m) = pick_audio_media_line(&in_group, audio_name) {
                    let rewritten = self.rewrite_media_line(m, base_url, ua);
                    out.push_str(&force_hls_audio_default(&rewritten));
                    out.push('\n');
                    emitted_audio_groups.insert(group);
                }
            }
        }

        let mut seen_sub_groups: HashSet<String> = HashSet::new();
        for &(inf, _) in &chosen {
            if let Some(sub_group) = hls_attr(inf, "SUBTITLES")
                && seen_sub_groups.insert(sub_group.clone())
            {
                for m in medias.iter().filter(|m| {
                    hls_attr(m, "TYPE").as_deref() == Some("SUBTITLES")
                        && hls_attr(m, "GROUP-ID").as_deref() == Some(sub_group.as_str())
                }) {
                    out.push_str(&self.rewrite_media_line(m, base_url, ua));
                    out.push('\n');
                }
            }
        }

        for (inf, uri) in chosen {
            let inf_line = match hls_attr(inf, "AUDIO") {
                Some(group) if !emitted_audio_groups.contains(&group) => {
                    remove_hls_attr(inf, "AUDIO")
                }
                _ => inf.to_string(),
            };
            out.push_str(&inf_line);
            out.push('\n');
            out.push_str(&self.register_sub_playlist_with_ua(&resolve_uri(base_url, uri), ua));
            out.push('\n');
        }
        out
    }

    fn rewrite_playlist(
        &self,
        text: &str,
        max_height: u32,
        base_url: Option<&Url>,
        ua: &'static str,
    ) -> String {
        enum LineOp<'a> {
            Raw(&'a str),
            PassLine(usize),
            HlsLine(usize),
            PassAttr(&'a str, usize),
            HlsAttr(&'a str, usize),
        }

        let lines: Vec<&str> = text.lines().collect();
        let height_of = |l: &str| -> Option<u32> {
            let r = hls_attr(l, "RESOLUTION")?;
            let (w, h) = r.split_once('x')?;
            Some(yt_core::quality_class(w.parse().ok()?, h.parse().ok()?))
        };
        let any_fits = max_height == 0
            || lines.iter().any(|l| {
                let t = l.trim();
                t.starts_with("#EXT-X-STREAM-INF")
                    && height_of(t).map(|h| h <= max_height).unwrap_or(true)
            });

        let mut ops: Vec<LineOp<'_>> = Vec::with_capacity(lines.len());
        let mut pass_reqs: Vec<(String, &'static str)> = Vec::new();
        let mut hls_reqs: Vec<(String, &'static str)> = Vec::new();
        let mut skip_next_uri = false;
        let mut next_is_playlist = false;
        for line in lines {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            if t.starts_with("#EXT-X-STREAM-INF") {
                if any_fits
                    && max_height > 0
                    && height_of(t).map(|h| h > max_height).unwrap_or(false)
                {
                    skip_next_uri = true;
                    continue;
                }
                next_is_playlist = true;
                ops.push(LineOp::Raw(t));
                continue;
            }
            if !t.starts_with('#') {
                if skip_next_uri {
                    skip_next_uri = false;
                    continue;
                }
                let resolved = resolve_uri(base_url, t);
                if next_is_playlist {
                    next_is_playlist = false;
                    let idx = hls_reqs.len();
                    hls_reqs.push((resolved, ua));
                    ops.push(LineOp::HlsLine(idx));
                } else {
                    let idx = pass_reqs.len();
                    pass_reqs.push((resolved, ua));
                    ops.push(LineOp::PassLine(idx));
                }
                continue;
            }
            let is_playlist_tag = t.starts_with("#EXT-X-MEDIA")
                || t.starts_with("#EXT-X-I-FRAME-STREAM-INF")
                || t.starts_with("#EXT-X-RENDITION-REPORT");
            if let Some(raw_uri) = find_uri_attr(t) {
                let resolved = resolve_uri(base_url, raw_uri);
                if is_playlist_tag {
                    let idx = hls_reqs.len();
                    hls_reqs.push((resolved, ua));
                    ops.push(LineOp::HlsAttr(t, idx));
                } else {
                    let idx = pass_reqs.len();
                    pass_reqs.push((resolved, ua));
                    ops.push(LineOp::PassAttr(t, idx));
                }
            } else {
                ops.push(LineOp::Raw(t));
            }
        }

        let (pass_ids, hls_ids) = if pass_reqs.is_empty() && hls_reqs.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let mut reg = self.registry.write();
            let pass_ids = reg.register_pass_batch(&pass_reqs);
            let hls_ids = hls_reqs
                .into_iter()
                .map(|(url, entry_ua)| {
                    reg.insert(StreamEntry::Hls {
                        url: Arc::from(url),
                        ua: entry_ua,
                    })
                })
                .collect::<Vec<_>>();
            (pass_ids, hls_ids)
        };

        let mut out = String::with_capacity(text.len());
        for op in ops {
            match op {
                LineOp::Raw(t) => out.push_str(t),
                LineOp::PassLine(idx) => {
                    let _ = write!(out, "http://127.0.0.1:{}/p/{}", self.port, pass_ids[idx]);
                }
                LineOp::HlsLine(idx) => {
                    let _ = write!(
                        out,
                        "http://127.0.0.1:{}/h/{}?max=0",
                        self.port, hls_ids[idx]
                    );
                }
                LineOp::PassAttr(t, idx) => {
                    let replacement = format!("http://127.0.0.1:{}/p/{}", self.port, pass_ids[idx]);
                    let rewritten = rewrite_uri_attr(t, |_| replacement)
                        .unwrap_or_else(|| t.to_string());
                    out.push_str(&rewritten);
                }
                LineOp::HlsAttr(t, idx) => {
                    let replacement = format!(
                        "http://127.0.0.1:{}/h/{}?max=0",
                        self.port, hls_ids[idx]
                    );
                    let rewritten = rewrite_uri_attr(t, |_| replacement)
                        .unwrap_or_else(|| t.to_string());
                    out.push_str(&rewritten);
                }
            }
            out.push('\n');
        }
        out
    }
}

fn audio_media_matches_name(m: &str, want: &str) -> bool {
    let name = yt_core::hls_media_name(m)
        .or_else(|| hls_attr(m, "NAME"))
        .unwrap_or_default();
    name == want
        || hls_attr(m, "LANGUAGE")
            .as_deref()
            .is_some_and(|lang| yt_core::streams::audio_lang_matches(lang, want))
        || yt_core::streams::audio_lang_matches(&name, want)
}

fn pick_audio_media_line<'a>(medias: &[&'a str], audio_name: Option<&str>) -> Option<&'a str> {
    let name_of = |m: &str| -> String {
        yt_core::hls_media_name(m)
            .or_else(|| hls_attr(m, "NAME"))
            .unwrap_or_default()
    };
    let group_num = |m: &str| -> Option<u64> { hls_attr(m, "GROUP-ID")?.parse::<u64>().ok() };
    let best_of = |iter: &mut dyn Iterator<Item = &&'a str>| -> Option<&'a str> {
        let mut best: Option<(&'a str, Option<u64>)> = None;
        for &m in iter {
            let g = group_num(m);
            let take = match best {
                None => true,
                Some((_, bg)) => match (g, bg) {
                    (Some(ng), Some(og)) => ng > og,
                    (Some(_), None) => true,
                    _ => false,
                },
            };
            if take {
                best = Some((m, g));
            }
        }
        best.map(|(m, _)| m)
    };
    audio_name
        .and_then(|want| {
            best_of(&mut medias.iter().filter(|m| name_of(m) == want))
                .or_else(|| {
                    best_of(&mut medias.iter().filter(|m| {
                        hls_attr(m, "LANGUAGE").as_deref().is_some_and(|lang| {
                            yt_core::streams::audio_lang_matches(lang, want)
                        })
                    }))
                })
                .or_else(|| {
                    best_of(
                        &mut medias
                            .iter()
                            .filter(|m| yt_core::streams::audio_lang_matches(&name_of(m), want)),
                    )
                })
        })
        .or_else(|| {
            best_of(
                &mut medias
                    .iter()
                    .filter(|m| name_of(m).to_ascii_lowercase().contains("original")),
            )
        })
        .or_else(|| {
            best_of(
                &mut medias
                    .iter()
                    .filter(|m| hls_attr(m, "DEFAULT").as_deref() == Some("YES")),
            )
        })
        .or_else(|| best_of(&mut medias.iter()))
}

fn force_hls_audio_default(line: &str) -> String {
    let mut out = set_hls_bool_attr(line, "DEFAULT", "YES");
    out = set_hls_bool_attr(&out, "AUTOSELECT", "YES");
    out
}

fn set_hls_bool_attr(line: &str, key: &str, val: &str) -> String {
    let needle = format!("{key}=");
    let mut offset = 0;
    while let Some(rel) = line[offset..].find(&needle) {
        let idx = offset + rel;
        let before = line[..idx].chars().next_back();
        if matches!(before, Some(':' | ',') | None) || before.is_some_and(char::is_whitespace) {
            let val_start = idx + needle.len();
            let rest = &line[val_start..];
            let val_end = rest.find(',').map_or(line.len(), |c| val_start + c);
            let mut out = String::with_capacity(line.len() + val.len());
            out.push_str(&line[..val_start]);
            out.push_str(val);
            out.push_str(&line[val_end..]);
            return out;
        }
        offset = idx + needle.len();
    }
    format!("{line},{key}={val}")
}

fn remove_hls_attr(line: &str, key: &str) -> String {
    let needle = format!("{key}=");
    let mut offset = 0;
    while let Some(rel) = line[offset..].find(&needle) {
        let idx = offset + rel;
        let before = line[..idx].chars().next_back();
        if matches!(before, Some(':' | ',') | None) || before.is_some_and(char::is_whitespace) {
            let val_start = idx + needle.len();
            let rest = &line[val_start..];
            let val_end = if let Some(after_open) = rest.strip_prefix('"') {
                match after_open.find('"') {
                    Some(close_rel) => val_start + 1 + close_rel + 1,
                    None => line.len(),
                }
            } else {
                rest.find(',').map_or(line.len(), |c| val_start + c)
            };
            let trimmed_prefix = line[..idx].trim_end();
            let (cut_start, cut_end) = if trimmed_prefix.ends_with(',') {
                (trimmed_prefix.len() - 1, val_end)
            } else if line[val_end..].starts_with(',') {
                (idx, val_end + 1)
            } else {
                (idx, val_end)
            };
            let mut out = String::with_capacity(line.len());
            out.push_str(&line[..cut_start]);
            out.push_str(&line[cut_end..]);
            return out;
        }
        offset = idx + needle.len();
    }
    line.to_string()
}

fn resolve_uri(base: Option<&Url>, raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(base) = base
        && let Ok(joined) = base.join(trimmed)
    {
        return joined.into();
    }
    trimmed.to_string()
}

fn hls_attr(line: &str, key: &str) -> Option<String> {
    let mut search = line;
    let needle = format!("{key}=");
    loop {
        let i = search.find(&needle)?;
        let before = search[..i].chars().next_back();
        let rest = &search[i + needle.len()..];
        if matches!(before, Some(':' | ',') | None) || before.is_some_and(char::is_whitespace) {
            return Some(match rest.strip_prefix('"') {
                Some(q) => q.split('"').next()?.to_string(),
                None => rest.split(',').next()?.trim().to_string(),
            });
        }
        search = rest;
    }
}

fn find_uri_attr(line: &str) -> Option<&str> {
    let mut offset = 0;
    while let Some(pos) = line[offset..].find("URI=\"") {
        let abs = offset + pos;
        let before = line[..abs].chars().next_back();
        if matches!(before, Some(':' | ',') | None) || before.is_some_and(char::is_whitespace) {
            let val_start = abs + 5;
            let rest = &line[val_start..];
            let val_end = rest.find('"')?;
            return Some(&rest[..val_end]);
        }
        offset = abs + 5;
    }
    None
}

fn rewrite_uri_attr(line: &str, rewrite: impl FnOnce(&str) -> String) -> Option<String> {
    let mut offset = 0;
    while let Some(pos) = line[offset..].find("URI=\"") {
        let abs = offset + pos;
        let before = line[..abs].chars().next_back();
        if matches!(before, Some(':' | ',') | None) || before.is_some_and(char::is_whitespace) {
            let val_start = abs + 5;
            let rest = &line[val_start..];
            let val_end = rest.find('"')?;
            let replacement = rewrite(&rest[..val_end]);
            let mut out = String::with_capacity(line.len() + replacement.len());
            out.push_str(&line[..val_start]);
            out.push_str(&replacement);
            out.push_str(&rest[val_end..]);
            return Some(out);
        }
        offset = abs + 5;
    }
    None
}

fn append_status_and_cors(head: &mut String, status: u16, reason: &str) {
    let _ = write!(
        head,
        "HTTP/1.1 {status} {reason}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges\r\n"
    );
}

async fn send_empty<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    status: u16,
    reason: &str,
    keep_alive: bool,
) -> std::io::Result<bool> {
    let mut head = String::new();
    append_status_and_cors(&mut head, status, reason);
    let conn = if keep_alive { "keep-alive" } else { "close" };
    let _ = write!(head, "Content-Length: 0\r\nConnection: {conn}\r\n\r\n");
    writer.write_all(head.as_bytes()).await?;
    writer.flush().await?;
    Ok(keep_alive)
}

#[allow(clippy::too_many_arguments)]
async fn send_bytes<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    status: u16,
    reason: &str,
    content_type: &str,
    cache_control: Option<&str>,
    body: &[u8],
    head_only: bool,
    keep_alive: bool,
) -> std::io::Result<bool> {
    let mut head = String::new();
    append_status_and_cors(&mut head, status, reason);
    let _ = write!(head, "Content-Type: {content_type}\r\n");
    if let Some(cc) = cache_control {
        let _ = write!(head, "Cache-Control: {cc}\r\n");
    }
    let conn = if keep_alive { "keep-alive" } else { "close" };
    let _ = write!(
        head,
        "Content-Length: {}\r\nConnection: {conn}\r\n\r\n",
        body.len()
    );
    writer.write_all(head.as_bytes()).await?;
    if !head_only && !body.is_empty() {
        writer.write_all(body).await?;
    }
    writer.flush().await?;
    Ok(keep_alive)
}

fn header_str(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[derive(Clone, Copy)]
enum ByteRange {
    FromTo(u64, Option<u64>),
    Suffix(u64),
}

enum ResolvedRange {
    Full(u64, u64),
    Partial(u64, u64),
    EmptyFull,
    Unsatisfiable,
}

fn parse_byte_range(header_val: &str) -> Option<ByteRange> {
    let trimmed = header_val.trim();
    let (unit, spec) = trimmed.split_once('=')?;
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return None;
    }
    let spec = spec.trim();
    if spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    let start_s = start_s.trim();
    let end_s = end_s.trim();
    if start_s.is_empty() {
        return Some(ByteRange::Suffix(end_s.parse::<u64>().ok()?));
    }
    let start = start_s.parse::<u64>().ok()?;
    let end = if end_s.is_empty() {
        None
    } else {
        Some(end_s.parse::<u64>().ok()?)
    };
    Some(ByteRange::FromTo(start, end))
}

fn resolve_range(range: Option<ByteRange>, total: u64) -> ResolvedRange {
    let Some(range) = range else {
        return if total == 0 {
            ResolvedRange::EmptyFull
        } else {
            ResolvedRange::Full(0, total - 1)
        };
    };
    if total == 0 {
        return ResolvedRange::Unsatisfiable;
    }
    match range {
        ByteRange::FromTo(start, end) => {
            if start >= total {
                return ResolvedRange::Unsatisfiable;
            }
            let end = end.unwrap_or(total - 1).min(total - 1);
            if end < start {
                return ResolvedRange::Unsatisfiable;
            }
            ResolvedRange::Partial(start, end)
        }
        ByteRange::Suffix(suffix) => {
            if suffix == 0 {
                return ResolvedRange::Unsatisfiable;
            }
            ResolvedRange::Partial(total.saturating_sub(suffix), total - 1)
        }
    }
}

fn extract_path_and_query(target: &str) -> String {
    if (target.starts_with("http://") || target.starts_with("https://"))
        && let Ok(parsed) = Url::parse(target)
    {
        return match parsed.query() {
            Some(q) => format!("{}?{q}", parsed.path()),
            None => parsed.path().to_string(),
        };
    }
    target.to_string()
}

async fn serve_hls_js<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    bytes: &[u8],
    head_only: bool,
    keep_alive: bool,
) -> std::io::Result<bool> {
    send_bytes(
        writer,
        200,
        "OK",
        "application/javascript; charset=utf-8",
        Some("public, max-age=86400"),
        bytes,
        head_only,
        keep_alive,
    )
    .await
}

async fn serve_style_css<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    bytes: &[u8],
    head_only: bool,
    keep_alive: bool,
) -> std::io::Result<bool> {
    send_bytes(
        writer,
        200,
        "OK",
        "text/css; charset=utf-8",
        Some("public, max-age=86400"),
        bytes,
        head_only,
        keep_alive,
    )
    .await
}

async fn serve_connection(stream: TcpStream, proxy: Arc<StreamProxy>) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);
    let (reader, mut writer) = stream.into_split();
    let mut buf_reader = BufReader::new(reader);
    let mut request_line = String::new();
    let mut header_line = String::new();

    for req_idx in 0..MAX_KEEP_ALIVE_REQUESTS {
        request_line.clear();
        let line_timeout = if req_idx == 0 {
            REQUEST_HEADER_TIMEOUT
        } else {
            KEEP_ALIVE_IDLE_TIMEOUT
        };
        let read_res = tokio::time::timeout(
            line_timeout,
            buf_reader.read_line(&mut request_line),
        )
        .await;
        match read_res {
            Ok(Ok(0)) | Err(_) => return Ok(()),
            Ok(Ok(_)) => {}
            Ok(Err(err)) => return Err(err),
        }

        let mut parts = request_line.split_whitespace();
        let Some(method) = parts.next() else {
            let _ = send_empty(&mut writer, 400, "Bad Request", false).await;
            return Ok(());
        };
        let Some(target) = parts.next() else {
            let _ = send_empty(&mut writer, 400, "Bad Request", false).await;
            return Ok(());
        };
        let http_version = parts.next().unwrap_or("HTTP/1.0");
        let is_http_1_1 = http_version.eq_ignore_ascii_case("HTTP/1.1");

        let mut raw_range: Option<String> = None;
        let mut client_wants_close = false;
        let mut headers_complete = false;
        for _ in 0..MAX_HEADER_LINES {
            header_line.clear();
            let line_res = tokio::time::timeout(
                REQUEST_HEADER_TIMEOUT,
                buf_reader.read_line(&mut header_line),
            )
            .await;
            match line_res {
                Ok(Ok(0)) | Err(_) => break,
                Ok(Ok(_)) => {
                    if header_line == "\r\n" || header_line == "\n" {
                        headers_complete = true;
                        break;
                    }
                    if let Some((name, value)) = header_line.split_once(':') {
                        let name = name.trim();
                        let val = value.trim();
                        if name.eq_ignore_ascii_case("range") {
                            if !val.is_empty() {
                                raw_range = Some(val.to_string());
                            }
                        } else if name.eq_ignore_ascii_case("connection")
                            && val
                                .split(',')
                                .any(|tok| tok.trim().eq_ignore_ascii_case("close"))
                        {
                            client_wants_close = true;
                        }
                    }
                }
                Ok(Err(err)) => return Err(err),
            }
        }
        if !headers_complete {
            let _ = send_empty(&mut writer, 400, "Bad Request", false).await;
            return Ok(());
        }

        let keep_alive = is_http_1_1 && !client_wants_close && req_idx + 1 < MAX_KEEP_ALIVE_REQUESTS;

        if method.eq_ignore_ascii_case("OPTIONS") {
            let mut head = String::new();
            append_status_and_cors(&mut head, 204, "No Content");
            head.push_str(
                "Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\n\
                 Access-Control-Allow-Headers: Range\r\n\
                 Content-Length: 0\r\n\
                 Connection: close\r\n\r\n",
            );
            writer.write_all(head.as_bytes()).await?;
            writer.flush().await?;
            return Ok(());
        }

        let head_only = method.eq_ignore_ascii_case("HEAD");
        if !method.eq_ignore_ascii_case("GET") && !head_only {
            let _ = send_empty(&mut writer, 405, "Method Not Allowed", false).await;
            return Ok(());
        }

        let normalized = extract_path_and_query(target);
        let (path, query) = normalized.split_once('?').unwrap_or((&normalized, ""));

        let stay_open = if path == "/assets/hls.min.js" {
            serve_hls_js(&mut writer, proxy.hls_js_bytes, head_only, keep_alive).await?
        } else if path == "/assets/style.css" {
            serve_style_css(&mut writer, proxy.style_css_bytes, head_only, keep_alive).await?
        } else if let Some(id_str) = path.strip_prefix("/h/") {
            let Ok(id) = id_str.parse::<u64>() else {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            };
            let Some(StreamEntry::Hls { url, ua }) = proxy.get_entry(id) else {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            };
            let mut max_height = 0u32;
            let mut audio: Option<String> = None;
            let mut codec_pref = String::new();
            let mut audio_only = false;
            let mut opts = HlsRewriteOptions::default();
            for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
                match k.as_ref() {
                    "max" => {
                        if let Ok(m) = v.parse::<u32>() {
                            max_height = m;
                        }
                    }
                    "audio" if !v.is_empty() => audio = Some(v.into_owned()),
                    "codec" => codec_pref = v.into_owned(),
                    "audio_only" => audio_only = matches!(v.as_ref(), "1" | "true"),
                    "pin" => opts.pin_single = matches!(v.as_ref(), "1" | "true"),
                    "hevc" => opts.allow_hevc = matches!(v.as_ref(), "1" | "true"),
                    "strict_codec" => opts.strict_codec = matches!(v.as_ref(), "1" | "true"),
                    _ => {}
                }
            }
            serve_playlist(
                &mut writer,
                &proxy,
                id,
                &url,
                ua,
                max_height,
                audio.as_deref(),
                &codec_pref,
                audio_only,
                opts,
                head_only,
                keep_alive,
            )
            .await?
        } else if let Some(id_str) = path.strip_prefix("/p/") {
            let Ok(id) = id_str.parse::<u64>() else {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            };
            let Some(StreamEntry::Pass { url, ua }) = proxy.get_entry(id) else {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            };
            serve_pass(
                &mut writer,
                &proxy,
                &url,
                ua,
                raw_range.as_deref(),
                head_only,
                keep_alive,
            )
            .await?
        } else if let Some(id_str) = path.strip_prefix("/s/") {
            let Ok(id) = id_str.parse::<u64>() else {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            };
            let Some(StreamEntry::Stream { url, len, mime, ua }) = proxy.get_entry(id) else {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            };
            serve_stream(
                &mut writer,
                &proxy,
                id,
                &url,
                ua,
                len,
                &mime,
                raw_range.as_deref(),
                head_only,
            )
            .await?
        } else if let Some(id_str) = path.strip_prefix("/c/") {
            let Ok(id) = id_str.parse::<u64>() else {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            };
            let Some(StreamEntry::Caption { url }) = proxy.get_entry(id) else {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            };
            serve_caption(&mut writer, &proxy, &url, head_only, keep_alive).await?
        } else if let Some(id_str) = path
            .strip_prefix("/local/")
            .or_else(|| path.strip_prefix("/file/"))
        {
            let Ok(id) = id_str.parse::<u64>() else {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            };
            let Some(StreamEntry::LocalFile {
                path: file_path,
                mime,
            }) = proxy.get_entry(id)
            else {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            };
            serve_local_file(
                &mut writer,
                &file_path,
                &mime,
                raw_range.as_deref(),
                head_only,
                keep_alive,
            )
            .await?
        } else if let Some(rest) = path.strip_prefix("/offline/") {
            let Some((id_str, rel_path)) = rest.split_once('/') else {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            };
            let Ok(id) = id_str.parse::<u64>() else {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            };
            let Some(StreamEntry::LocalDir { dir }) = proxy.get_entry(id) else {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            };
            if !is_safe_single_filename(rel_path) {
                return send_empty(&mut writer, 404, "Not Found", false)
                    .await
                    .map(|_| ());
            }
            let file_path = dir.join(rel_path);
            let mime = offline_mime(&file_path);
            serve_local_file(
                &mut writer,
                &file_path,
                mime,
                raw_range.as_deref(),
                head_only,
                keep_alive,
            )
            .await?
        } else {
            send_empty(&mut writer, 404, "Not Found", false).await?
        };

        if !stay_open {
            return Ok(());
        }
    }
    Ok(())
}

fn is_retryable_status(status: StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504)
}

fn retry_backoff(attempt: u64) -> Duration {
    Duration::from_millis((RETRY_BASE_MS * (1u64 << attempt.min(3))).min(2500))
}

async fn send_upstream_get(
    proxy: &StreamProxy,
    url: &str,
    ua: &str,
    range: Option<&str>,
) -> Result<reqwest::Response, reqwest::Error> {
    send_upstream_get_with_timeout(proxy, url, ua, range, PINNED_CONNECT_TIMEOUT).await
}

async fn send_upstream_get_with_timeout(
    proxy: &StreamProxy,
    url: &str,
    ua: &str,
    range: Option<&str>,
    pinned_timeout: Duration,
) -> Result<reqwest::Response, reqwest::Error> {
    send_upstream_get_with_timeout_and_cookie(proxy, url, ua, range, None, pinned_timeout).await
}

async fn send_upstream_get_with_timeout_and_cookie(
    proxy: &StreamProxy,
    url: &str,
    ua: &str,
    range: Option<&str>,
    cookie: Option<&str>,
    pinned_timeout: Duration,
) -> Result<reqwest::Response, reqwest::Error> {
    let clients = proxy.http_clients();
    let (client, pinned) = clients.client_for_url(url);
    let send = |c: reqwest::Client| {
        let mut req = c.get(url).header(USER_AGENT, ua);
        if let Some(range) = range {
            req = req.header(RANGE, range);
        }
        if let Some(cookie) = cookie {
            req = req.header(COOKIE, cookie);
        }
        req.send()
    };
    if !pinned {
        return send(client).await;
    }
    let family = extract_url_ip_family(url);
    if proxy.is_pinned_family_bypassed(family) {
        return send(clients.default_client()).await;
    }
    match tokio::time::timeout(pinned_timeout, send(client)).await {
        Ok(Ok(resp)) => {
            proxy.record_pinned_success(family);
            Ok(resp)
        }
        Ok(Err(err)) => {
            let failures = proxy.record_pinned_failure(family);
            tracing::debug!(
                url,
                error = %err,
                failures,
                "pinned upstream request failed, retrying default client"
            );
            send(clients.default_client()).await
        }
        Err(_) => {
            let failures = proxy.record_pinned_failure(family);
            tracing::debug!(
                url,
                timeout_ms = pinned_timeout.as_millis(),
                failures,
                "pinned upstream request timed out, retrying default client"
            );
            send(clients.default_client()).await
        }
    }
}

async fn send_upstream_error<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    status: Option<StatusCode>,
    keep_alive: bool,
) -> std::io::Result<bool> {
    if let Some(s) = status
        && s.is_client_error()
    {
        return send_empty(
            writer,
            s.as_u16(),
            s.canonical_reason().unwrap_or("Error"),
            keep_alive,
        )
        .await;
    }
    send_empty(writer, 502, "Bad Gateway", keep_alive).await
}

async fn fetch_bytes_with_retries(
    proxy: &StreamProxy,
    url: &str,
    ua: &str,
) -> Result<(Url, Bytes), Option<StatusCode>> {
    fetch_bytes_with_retries_and_cookie(proxy, url, ua, None).await
}

async fn fetch_bytes_with_retries_and_cookie(
    proxy: &StreamProxy,
    url: &str,
    ua: &str,
    cookie: Option<&str>,
) -> Result<(Url, Bytes), Option<StatusCode>> {
    let mut last_status = None;
    let started = Instant::now();
    for attempt in 0..=MAX_RETRIES {
        match send_upstream_get_with_timeout_and_cookie(
            proxy,
            url,
            ua,
            None,
            cookie,
            PINNED_CONNECT_TIMEOUT,
        )
        .await
        {
            Ok(resp) if resp.status().as_u16() < 400 => {
                let resolved = resp.url().clone();
                match resp.bytes().await {
                    Ok(body) => return Ok((resolved, body)),
                    Err(err) => {
                        tracing::debug!(url, error = %err, attempt, "upstream body read failed");
                        last_status = None;
                    }
                }
            }
            Ok(resp) => {
                let status = resp.status();
                last_status = Some(status);
                if !is_retryable_status(status) {
                    tracing::warn!(url, status = %status, "upstream fetch failed with non-retryable status");
                    return Err(Some(status));
                }
                tracing::debug!(url, status = %status, attempt, "upstream fetch failed");
            }
            Err(err) => {
                last_status = None;
                tracing::debug!(url, error = %err, attempt, "upstream request failed");
            }
        }
        if attempt < MAX_RETRIES && started.elapsed() < MAX_RETRY_ELAPSED {
            tokio::time::sleep(retry_backoff(attempt)).await;
        } else {
            break;
        }
    }
    tracing::warn!(url, status = ?last_status, "upstream fetch exhausted retries");
    Err(last_status)
}

#[allow(clippy::too_many_arguments)]
async fn serve_playlist<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    proxy: &StreamProxy,
    id: u64,
    url: &str,
    ua: &'static str,
    max_height: u32,
    audio: Option<&str>,
    codec_pref: &str,
    audio_only: bool,
    opts: HlsRewriteOptions,
    head_only: bool,
    keep_alive: bool,
) -> std::io::Result<bool> {
    let (resolved_url, text) = if let Some(cached) = proxy.get_cached_hls_manifest(id) {
        cached
    } else {
        let (resolved, body_bytes) = match fetch_bytes_with_retries(proxy, url, ua).await {
            Ok(res) => res,
            Err(status) => return send_upstream_error(writer, status, false).await,
        };
        (resolved, String::from_utf8_lossy(&body_bytes).into_owned())
    };
    if !text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .starts_with("#EXTM3U")
    {
        return send_empty(writer, 502, "Bad Gateway", false).await;
    }
    let body = if text.contains("#EXT-X-STREAM-INF") {
        if audio_only {
            let audio_medias: Vec<&str> = text
                .lines()
                .map(str::trim)
                .filter(|l| {
                    l.starts_with("#EXT-X-MEDIA")
                        && hls_attr(l, "TYPE").as_deref() == Some("AUDIO")
                        && hls_attr(l, "URI").is_some_and(|u| !u.trim().is_empty())
                })
                .collect();
            if let Some(m) = pick_audio_media_line(&audio_medias, audio)
                && let Some(raw_uri) = hls_attr(m, "URI")
            {
                let audio_uri = resolve_uri(Some(&resolved_url), &raw_uri);
                let (audio_resolved, audio_bytes) =
                    match fetch_bytes_with_retries(proxy, &audio_uri, ua).await {
                        Ok(res) => res,
                        Err(status) => return send_upstream_error(writer, status, false).await,
                    };
                let audio_text = String::from_utf8_lossy(&audio_bytes);
                if !audio_text
                    .trim_start_matches('\u{feff}')
                    .trim_start()
                    .starts_with("#EXTM3U")
                {
                    return send_empty(writer, 502, "Bad Gateway", false).await;
                }
                proxy.rewrite_playlist(&audio_text, 0, Some(&audio_resolved), ua)
            } else {
                proxy.rewrite_master_with_options(
                    &text,
                    max_height,
                    audio,
                    codec_pref,
                    true,
                    Some(&resolved_url),
                    ua,
                    opts,
                )
            }
        } else {
            proxy.rewrite_master_with_options(
                &text,
                max_height,
                audio,
                codec_pref,
                false,
                Some(&resolved_url),
                ua,
                opts,
            )
        }
    } else {
        proxy.rewrite_playlist(&text, max_height, Some(&resolved_url), ua)
    };

    send_bytes(
        writer,
        200,
        "OK",
        "application/vnd.apple.mpegurl",
        Some("no-cache, no-store"),
        body.as_bytes(),
        head_only,
        keep_alive,
    )
    .await
}

fn caption_cookie_for_url(proxy: &StreamProxy, url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host == "youtube.com" || host.ends_with(".youtube.com") {
        proxy.caption_cookie.read().clone()
    } else {
        None
    }
}

fn caption_cues_to_vtt(raw_bytes: &[u8]) -> Option<Vec<u8>> {
    let raw = String::from_utf8_lossy(raw_bytes);
    if raw.trim().is_empty() {
        return None;
    }
    let cues = yt_core::transcript::parse_transcript(&raw);
    if cues.is_empty() {
        return None;
    }
    let transcript = yt_core::types::Transcript {
        lang: String::new(),
        name: String::new(),
        cues,
    };
    Some(transcript.to_vtt().into_bytes())
}

async fn serve_caption<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    proxy: &StreamProxy,
    url: &str,
    head_only: bool,
    keep_alive: bool,
) -> std::io::Result<bool> {
    let cookie = caption_cookie_for_url(proxy, url);
    let mut primary_body: Option<Bytes> = None;
    let mut primary_err: Option<Option<StatusCode>> = None;

    match fetch_bytes_with_retries_and_cookie(
        proxy,
        url,
        stream_user_agent(url),
        cookie.as_deref(),
    )
    .await
    {
        Ok((_, body_bytes)) => {
            if let Some(vtt) = caption_cues_to_vtt(&body_bytes) {
                return send_bytes(
                    writer,
                    200,
                    "OK",
                    "text/vtt; charset=utf-8",
                    None,
                    &vtt,
                    head_only,
                    keep_alive,
                )
                .await;
            }
            primary_body = Some(body_bytes);
        }
        Err(status) => {
            primary_err = Some(status);
        }
    }

    let primary_fmt = Url::parse(url).ok().and_then(|u| {
        u.query_pairs()
            .find(|(k, _)| k == "fmt")
            .map(|(_, v)| v.into_owned())
    });

    for fmt in ["json3", "srv3"] {
        if primary_fmt
            .as_deref()
            .is_some_and(|f| f.eq_ignore_ascii_case(fmt))
        {
            continue;
        }
        let fallback_url = yt_core::transcript::build_timedtext_url(url, fmt, None);
        if fallback_url == url {
            continue;
        }
        let fb_cookie = caption_cookie_for_url(proxy, &fallback_url);
        if let Ok((_, fb_bytes)) = fetch_bytes_with_retries_and_cookie(
            proxy,
            &fallback_url,
            stream_user_agent(&fallback_url),
            fb_cookie.as_deref(),
        )
        .await
            && let Some(vtt) = caption_cues_to_vtt(&fb_bytes)
        {
            return send_bytes(
                writer,
                200,
                "OK",
                "text/vtt; charset=utf-8",
                None,
                &vtt,
                head_only,
                keep_alive,
            )
            .await;
        }
    }

    if let Some(body_bytes) = primary_body {
        return send_bytes(
            writer,
            200,
            "OK",
            "text/vtt; charset=utf-8",
            None,
            &body_bytes,
            head_only,
            keep_alive,
        )
        .await;
    }

    send_upstream_error(writer, primary_err.flatten(), false).await
}

async fn serve_pass<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    proxy: &StreamProxy,
    url: &str,
    ua: &str,
    range_header: Option<&str>,
    head_only: bool,
    keep_alive: bool,
) -> std::io::Result<bool> {
    let mut upstream = None;
    let mut last_status = None;
    let started = Instant::now();
    for attempt in 0..=MAX_RETRIES {
        match send_upstream_get(proxy, url, ua, range_header).await {
            Ok(resp)
                if resp.status().as_u16() < 400
                    || resp.status() == StatusCode::RANGE_NOT_SATISFIABLE =>
            {
                let status = resp.status();
                let headers = resp.headers().clone();
                if head_only || status == StatusCode::RANGE_NOT_SATISFIABLE {
                    upstream = Some((status, headers, None, None));
                    break;
                }
                let mut stream = resp.bytes_stream();
                let mut first_chunk: Option<Bytes> = None;
                let mut read_err = None;
                while let Some(item) = stream.next().await {
                    match item {
                        Ok(b) if b.is_empty() => continue,
                        Ok(b) => {
                            first_chunk = Some(b);
                            break;
                        }
                        Err(err) => {
                            read_err = Some(err);
                            break;
                        }
                    }
                }
                if let Some(err) = read_err {
                    last_status = None;
                    tracing::debug!(
                        url,
                        error = %err,
                        attempt,
                        "pass-through initial chunk read failed"
                    );
                } else {
                    let remaining = first_chunk.as_ref().map(|_| stream);
                    upstream = Some((status, headers, first_chunk, remaining));
                    break;
                }
            }
            Ok(resp) => {
                let status = resp.status();
                last_status = Some(status);
                if !is_retryable_status(status) {
                    tracing::warn!(
                        url,
                        status = %status,
                        "pass-through upstream failed with non-retryable status"
                    );
                    return send_upstream_error(writer, Some(status), false).await;
                }
                tracing::debug!(
                    url,
                    status = %status,
                    attempt,
                    "pass-through upstream error status"
                );
            }
            Err(err) => {
                last_status = None;
                tracing::debug!(
                    url,
                    error = %err,
                    attempt,
                    "pass-through upstream request failed"
                );
            }
        }
        if attempt < MAX_RETRIES && started.elapsed() < MAX_RETRY_ELAPSED {
            tokio::time::sleep(retry_backoff(attempt)).await;
        } else {
            break;
        }
    }

    let Some((status, headers, first_chunk, stream_opt)) = upstream else {
        tracing::warn!(url, status = ?last_status, "pass-through upstream exhausted retries");
        return send_upstream_error(writer, last_status, false).await;
    };

    let code = status.as_u16();
    let reason = status.canonical_reason().unwrap_or(if code == 206 {
        "Partial Content"
    } else {
        "OK"
    });
    let mut head = String::new();
    append_status_and_cors(&mut head, code, reason);

    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        if let Some(cr) = header_str(&headers, CONTENT_RANGE) {
            let _ = write!(head, "Content-Range: {cr}\r\n");
        }
        let conn = if keep_alive { "keep-alive" } else { "close" };
        let _ = write!(
            head,
            "Cache-Control: no-store\r\nContent-Length: 0\r\nConnection: {conn}\r\n\r\n"
        );
        writer.write_all(head.as_bytes()).await?;
        writer.flush().await?;
        return Ok(keep_alive);
    }

    let expected_len = header_str(&headers, CONTENT_LENGTH).and_then(|s| s.parse::<u64>().ok());
    let can_keep_alive = keep_alive && (head_only || expected_len.is_some());
    let content_type = header_str(&headers, CONTENT_TYPE).unwrap_or("application/octet-stream");
    let _ = write!(head, "Content-Type: {content_type}\r\n");
    let _ = write!(head, "Cache-Control: no-store\r\n");
    if let Some(cl) = header_str(&headers, CONTENT_LENGTH) {
        let _ = write!(head, "Content-Length: {cl}\r\n");
    }
    if let Some(cr) = header_str(&headers, CONTENT_RANGE) {
        let _ = write!(head, "Content-Range: {cr}\r\n");
    }
    if let Some(ar) = header_str(&headers, ACCEPT_RANGES) {
        let _ = write!(head, "Accept-Ranges: {ar}\r\n");
    }
    let conn = if can_keep_alive { "keep-alive" } else { "close" };
    let _ = write!(head, "Connection: {conn}\r\n\r\n");

    writer.write_all(head.as_bytes()).await?;
    if head_only {
        writer.flush().await?;
        return Ok(can_keep_alive);
    }

    let mut written = 0u64;
    if let Some(chunk) = first_chunk {
        if let Err(err) = writer.write_all(&chunk).await {
            tracing::debug!(url, error = %err, "pass-through client write aborted");
            return Ok(false);
        }
        written += chunk.len() as u64;
    }
    if let Some(mut stream) = stream_opt {
        while let Some(item) = stream.next().await {
            let chunk: Bytes = match item {
                Ok(b) => b,
                Err(err) => {
                    tracing::warn!(url, error = %err, "pass-through stream read failed");
                    return Err(std::io::Error::other(err));
                }
            };
            if !chunk.is_empty() {
                if let Err(err) = writer.write_all(&chunk).await {
                    tracing::debug!(url, error = %err, "pass-through client write aborted");
                    return Ok(false);
                }
                written += chunk.len() as u64;
            }
        }
    }
    writer.flush().await?;
    Ok(can_keep_alive && expected_len == Some(written))
}

async fn probe_content_length(
    proxy: &StreamProxy,
    url: &str,
    ua: &str,
) -> Result<u64, Option<StatusCode>> {
    let mut last_status = None;
    let started = Instant::now();
    for attempt in 0..=MAX_RETRIES {
        match send_upstream_get(proxy, url, ua, Some("bytes=0-0")).await {
            Ok(resp) => {
                if let Some(cr) = header_str(resp.headers(), CONTENT_RANGE)
                    && let Some(total) = cr.rsplit('/').next().and_then(|s| s.trim().parse().ok())
                {
                    return Ok(total);
                }
                let status = resp.status();
                if status == StatusCode::OK
                    && let Some(cl) = header_str(resp.headers(), CONTENT_LENGTH)
                    && let Ok(total) = cl.parse::<u64>()
                {
                    return Ok(total);
                }
                if status.as_u16() >= 400 {
                    last_status = Some(status);
                    if !is_retryable_status(status) {
                        tracing::warn!(
                            url,
                            status = %status,
                            "content-length probe failed with non-retryable status"
                        );
                        return Err(Some(status));
                    }
                    tracing::debug!(url, status = %status, attempt, "content-length probe error status");
                } else {
                    last_status = None;
                }
            }
            Err(err) => {
                last_status = None;
                tracing::debug!(url, error = %err, attempt, "content-length probe request failed");
            }
        }
        if attempt < MAX_RETRIES && started.elapsed() < MAX_RETRY_ELAPSED {
            tokio::time::sleep(retry_backoff(attempt)).await;
        } else {
            break;
        }
    }
    tracing::warn!(url, status = ?last_status, "content-length probe exhausted retries");
    Err(last_status)
}

fn is_safe_single_filename(rel_path: &str) -> bool {
    if rel_path.is_empty()
        || rel_path == "."
        || rel_path == ".."
        || rel_path.contains(['/', '\\', '\0'])
        || rel_path.contains("..")
    {
        return false;
    }
    let mut components = Path::new(rel_path).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

fn offline_mime(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("m3u8") => "application/vnd.apple.mpegurl",
        Some("ts") => "video/mp2t",
        Some("m4s" | "mp4" | "m4v") => "video/mp4",
        Some("m4a") => "audio/mp4",
        Some("aac") => "audio/aac",
        Some("vtt") => "text/vtt; charset=utf-8",
        Some("webm") => "video/webm",
        _ => "application/octet-stream",
    }
}

fn is_benign_disconnect(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
    )
}

enum RangeResponse {
    Done,
    Body { start: u64, end: u64 },
}

async fn write_ranged_head<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    total: u64,
    mime: &str,
    range_header: Option<&str>,
    head_only: bool,
    keep_alive: bool,
) -> std::io::Result<RangeResponse> {
    let conn = if keep_alive { "keep-alive" } else { "close" };
    let parsed_range = range_header.and_then(parse_byte_range);
    let (is_partial, start, end) = match resolve_range(parsed_range, total) {
        ResolvedRange::Full(s, e) => (false, s, e),
        ResolvedRange::Partial(s, e) => (true, s, e),
        ResolvedRange::EmptyFull => {
            let mut head = String::new();
            append_status_and_cors(&mut head, 200, "OK");
            let _ = write!(
                head,
                "Content-Type: {mime}\r\n\
                 Cache-Control: no-store\r\n\
                 Accept-Ranges: bytes\r\n\
                 Content-Length: 0\r\n\
                 Connection: {conn}\r\n\r\n"
            );
            writer.write_all(head.as_bytes()).await?;
            writer.flush().await?;
            return Ok(RangeResponse::Done);
        }
        ResolvedRange::Unsatisfiable => {
            let mut head = String::new();
            append_status_and_cors(&mut head, 416, "Range Not Satisfiable");
            let _ = write!(
                head,
                "Cache-Control: no-store\r\n\
                 Content-Range: bytes */{total}\r\n\
                 Content-Length: 0\r\n\
                 Connection: {conn}\r\n\r\n"
            );
            writer.write_all(head.as_bytes()).await?;
            writer.flush().await?;
            return Ok(RangeResponse::Done);
        }
    };

    let body_len = end - start + 1;
    let mut head = String::new();
    if is_partial {
        append_status_and_cors(&mut head, 206, "Partial Content");
        let _ = write!(
            head,
            "Content-Type: {mime}\r\n\
             Cache-Control: no-store\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Range: bytes {start}-{end}/{total}\r\n\
             Content-Length: {body_len}\r\n\
             Connection: {conn}\r\n\r\n"
        );
    } else {
        append_status_and_cors(&mut head, 200, "OK");
        let _ = write!(
            head,
            "Content-Type: {mime}\r\n\
             Cache-Control: no-store\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Length: {body_len}\r\n\
             Connection: {conn}\r\n\r\n"
        );
    }
    writer.write_all(head.as_bytes()).await?;
    if head_only {
        writer.flush().await?;
        return Ok(RangeResponse::Done);
    }
    Ok(RangeResponse::Body { start, end })
}

async fn serve_local_file<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    path: &Path,
    mime: &str,
    range_header: Option<&str>,
    head_only: bool,
    keep_alive: bool,
) -> std::io::Result<bool> {
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return send_empty(writer, 404, "Not Found", false).await;
    };
    let Ok(meta) = file.metadata().await else {
        return send_empty(writer, 404, "Not Found", false).await;
    };
    if !meta.is_file() {
        return send_empty(writer, 404, "Not Found", false).await;
    }

    let RangeResponse::Body { start, end } =
        write_ranged_head(writer, meta.len(), mime, range_header, head_only, keep_alive).await?
    else {
        return Ok(keep_alive);
    };

    file.seek(SeekFrom::Start(start)).await?;
    let mut remaining = end - start + 1;
    let mut buf = vec![0u8; LOCAL_FILE_CHUNK];
    while remaining > 0 {
        let to_read = remaining.min(LOCAL_FILE_CHUNK as u64) as usize;
        let n = match file.read(&mut buf[..to_read]).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if let Err(err) = writer.write_all(&buf[..n]).await {
            if is_benign_disconnect(&err) {
                tracing::debug!(path = %path.display(), error = %err, "local file client disconnected");
                return Ok(false);
            }
            return Err(err);
        }
        remaining -= n as u64;
    }
    match writer.flush().await {
        Ok(()) => Ok(keep_alive && remaining == 0),
        Err(err) if is_benign_disconnect(&err) => Ok(false),
        Err(err) => Err(err),
    }
}

type ChunkPrefetchHandle = tokio::task::JoinHandle<Result<reqwest::Response, Option<StatusCode>>>;

struct PrefetchTask(Option<(u64, u64, ChunkPrefetchHandle)>);

impl Drop for PrefetchTask {
    fn drop(&mut self) {
        if let Some((_, _, handle)) = self.0.take() {
            handle.abort();
        }
    }
}

async fn fetch_stream_chunk(
    proxy: Arc<StreamProxy>,
    url: String,
    ua: &'static str,
    start: u64,
    end: u64,
) -> Result<reqwest::Response, Option<StatusCode>> {
    let range_val = format!("bytes={start}-{end}");
    let mut last_status = None;
    let chunk_started = Instant::now();

    for attempt in 0..=MAX_RETRIES {
        match send_upstream_get(&proxy, &url, ua, Some(&range_val)).await {
            Ok(r)
                if r.status() == StatusCode::PARTIAL_CONTENT
                    || (r.status() == StatusCode::OK && start == 0) =>
            {
                return Ok(r);
            }
            Ok(r) => {
                let status = r.status();
                last_status = Some(status);
                if !is_retryable_status(status) {
                    tracing::warn!(
                        url = %url,
                        start,
                        end,
                        status = %status,
                        "ranged upstream failed with non-retryable status"
                    );
                    return Err(Some(status));
                }
                tracing::debug!(
                    start,
                    end,
                    status = %status,
                    attempt,
                    "ranged upstream status"
                );
            }
            Err(err) => {
                last_status = None;
                tracing::debug!(
                    start,
                    end,
                    error = %err,
                    attempt,
                    "ranged upstream request failed"
                );
            }
        }
        if attempt < MAX_RETRIES && chunk_started.elapsed() < MAX_RETRY_ELAPSED {
            tokio::time::sleep(retry_backoff(attempt)).await;
        } else {
            break;
        }
    }

    tracing::warn!(
        url = %url,
        start,
        end,
        status = ?last_status,
        "ranged upstream exhausted retries"
    );
    Err(last_status)
}

#[allow(clippy::too_many_arguments)]
async fn serve_stream<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    proxy: &Arc<StreamProxy>,
    id: u64,
    url: &str,
    ua: &'static str,
    len: Option<u64>,
    mime: &str,
    range_header: Option<&str>,
    head_only: bool,
) -> std::io::Result<bool> {
    let parsed_range = range_header.and_then(parse_byte_range);
    let mut prefetched_resp: Option<reqwest::Response> = None;
    let total = match len {
        Some(total) => total,
        None if !head_only && matches!(parsed_range, None | Some(ByteRange::FromTo(0, _))) => {
            let probe_end = match parsed_range {
                Some(ByteRange::FromTo(0, Some(req_end))) => req_end.min(FIRST_CHUNK - 1),
                _ => FIRST_CHUNK - 1,
            };
            let range_val = format!("bytes=0-{probe_end}");
            let mut combined: Option<(reqwest::Response, u64)> = None;
            let mut last_status = None;
            let mut fallback_probe = false;
            let started = Instant::now();
            for attempt in 0..=MAX_RETRIES {
                match send_upstream_get(proxy, url, ua, Some(&range_val)).await {
                    Ok(resp) => {
                        let status = resp.status();
                        let cr_total = header_str(resp.headers(), CONTENT_RANGE)
                            .and_then(|cr| cr.rsplit('/').next())
                            .and_then(|s| s.trim().parse::<u64>().ok());
                        if status == StatusCode::PARTIAL_CONTENT
                            && let Some(total) = cr_total
                        {
                            combined = Some((resp, total));
                            break;
                        }
                        if status == StatusCode::OK
                            && let Some(total) = header_str(resp.headers(), CONTENT_LENGTH)
                                .and_then(|cl| cl.parse::<u64>().ok())
                        {
                            combined = Some((resp, total));
                            break;
                        }
                        if status == StatusCode::RANGE_NOT_SATISFIABLE {
                            if let Some(total) = cr_total {
                                proxy.set_stream_len(id, total);
                                let _ = write_ranged_head(
                                    writer,
                                    total,
                                    mime,
                                    range_header,
                                    false,
                                    false,
                                )
                                .await?;
                                return Ok(false);
                            }
                            fallback_probe = true;
                            break;
                        }
                        if status.as_u16() >= 400 {
                            last_status = Some(status);
                            if !is_retryable_status(status) {
                                tracing::warn!(
                                    url,
                                    status = %status,
                                    "combined stream probe failed with non-retryable status"
                                );
                                return send_upstream_error(writer, Some(status), false).await;
                            }
                            tracing::debug!(
                                url,
                                status = %status,
                                attempt,
                                "combined stream probe error status"
                            );
                        } else {
                            fallback_probe = true;
                            break;
                        }
                    }
                    Err(err) => {
                        last_status = None;
                        tracing::debug!(
                            url,
                            error = %err,
                            attempt,
                            "combined stream probe request failed"
                        );
                    }
                }
                if attempt < MAX_RETRIES && started.elapsed() < MAX_RETRY_ELAPSED {
                    tokio::time::sleep(retry_backoff(attempt)).await;
                } else {
                    break;
                }
            }
            if let Some((resp, total)) = combined {
                proxy.set_stream_len(id, total);
                prefetched_resp = Some(resp);
                total
            } else if fallback_probe {
                match probe_content_length(proxy, url, ua).await {
                    Ok(total) => {
                        proxy.set_stream_len(id, total);
                        total
                    }
                    Err(status) => return send_upstream_error(writer, status, false).await,
                }
            } else {
                return send_upstream_error(writer, last_status, false).await;
            }
        }
        None => match probe_content_length(proxy, url, ua).await {
            Ok(total) => {
                proxy.set_stream_len(id, total);
                total
            }
            Err(status) => return send_upstream_error(writer, status, false).await,
        },
    };

    let (start, end) = match resolve_range(parsed_range, total) {
        ResolvedRange::EmptyFull | ResolvedRange::Unsatisfiable => {
            let _ = write_ranged_head(writer, total, mime, range_header, head_only, false).await?;
            return Ok(false);
        }
        ResolvedRange::Full(s, e) | ResolvedRange::Partial(s, e) => {
            if head_only {
                let _ = write_ranged_head(writer, total, mime, range_header, true, false).await?;
                return Ok(false);
            }
            (s, e)
        }
    };

    let mut pos = start;
    let mut first = true;
    let mut headers_sent = false;
    let mut stalls = 0usize;
    let mut next_chunk_task = PrefetchTask(None);
    while pos <= end {
        let is_first = first;
        let size = if is_first { FIRST_CHUNK } else { CHUNK };
        first = false;
        let chunk_start = pos;
        let chunk_end = pos.saturating_add(size - 1).min(end);
        let r = if let Some(resp) = prefetched_resp.take() {
            resp
        } else {
            let fetched = if let Some((pref_start, pref_end, handle)) = next_chunk_task.0.take() {
                if pref_start == pos && pref_end == chunk_end {
                    match handle.await {
                        Ok(res) => res,
                        Err(_) => Err(None),
                    }
                } else {
                    handle.abort();
                    fetch_stream_chunk(Arc::clone(proxy), url.to_string(), ua, pos, chunk_end).await
                }
            } else {
                fetch_stream_chunk(Arc::clone(proxy), url.to_string(), ua, pos, chunk_end).await
            };
            match fetched {
                Ok(r) => r,
                Err(last_status) => {
                    if !headers_sent {
                        return send_upstream_error(writer, last_status, false).await;
                    }
                    return Ok(false);
                }
            }
        };

        let is_full_body = r.status() == StatusCode::OK;

        if !headers_sent {
            let RangeResponse::Body { .. } =
                write_ranged_head(writer, total, mime, range_header, false, false).await?
            else {
                return Ok(false);
            };
            headers_sent = true;
        }

        let mut chunk_written = 0u64;
        let mut stream = r.bytes_stream();
        while let Some(item) = stream.next().await {
            let bytes: Bytes = match item {
                Ok(b) => b,
                Err(err) => {
                    tracing::debug!(pos, error = %err, "ranged chunk stream error");
                    break;
                }
            };
            if bytes.is_empty() {
                continue;
            }
            let remaining = (end - pos + 1) as usize;
            let slice = &bytes[..bytes.len().min(remaining)];
            if let Err(err) = writer.write_all(slice).await {
                tracing::debug!(pos, error = %err, "ranged client disconnected");
                return Ok(false);
            }
            pos += slice.len() as u64;
            chunk_written += slice.len() as u64;
            if pos > end {
                break;
            }
            if !is_first
                && !is_full_body
                && next_chunk_task.0.is_none()
                && chunk_end < end
                && chunk_written >= CHUNK / 2
            {
                let next_start = chunk_end + 1;
                let next_end = next_start.saturating_add(CHUNK - 1).min(end);
                next_chunk_task.0 = Some((
                    next_start,
                    next_end,
                    tokio::spawn(fetch_stream_chunk(
                        Arc::clone(proxy),
                        url.to_string(),
                        ua,
                        next_start,
                        next_end,
                    )),
                ));
            }
        }

        if pos == chunk_start {
            stalls += 1;
            if stalls > MAX_STALLS {
                tracing::warn!(pos, chunk_end, "ranged stream exceeded stall limit");
                return Ok(false);
            }
            tokio::time::sleep(Duration::from_millis(200 * stalls as u64)).await;
        } else {
            stalls = 0;
        }
    }

    writer.flush().await?;
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;

    struct TempPathGuard(PathBuf);

    impl Drop for TempPathGuard {
        fn drop(&mut self) {
            if self.0.is_dir() {
                let _ = std::fs::remove_dir_all(&self.0);
            } else {
                let _ = std::fs::remove_file(&self.0);
            }
        }
    }

    fn unique_temp_path(label: &str) -> PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("yt_proxy_{label}_{pid}_{nanos}_{seq}"))
    }

    #[tokio::test]
    async fn rewrite_master_prunes_to_best_video_audio_and_subtitles() {
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let base = Url::parse("https://manifest.googlevideo.com/api/manifest/hls_playlist/master.m3u8").unwrap();
        let master = "\
#EXTM3U
#EXT-X-INDEPENDENT-SEGMENTS
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a_low\",NAME=\"English original\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio/low_en.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a_high\",NAME=\"English original\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio/high_en.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a_high\",NAME=\"Spanish\",LANGUAGE=\"es\",DEFAULT=NO,URI=\"audio/high_es.m3u8\"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"English\",LANGUAGE=\"en\",URI=\"subs/en.m3u8\"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"other_subs\",NAME=\"Unused\",LANGUAGE=\"fr\",URI=\"subs/fr.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=500000,CODECS=\"avc1.4d401f,mp4a.40.2\",RESOLUTION=640x360,AUDIO=\"a_low\",SUBTITLES=\"subs\"
video/360.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2500000,CODECS=\"avc1.640028,mp4a.40.2\",RESOLUTION=1920x1080,AUDIO=\"a_high\",SUBTITLES=\"subs\"
video/1080_h264.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3500000,CODECS=\"vp09.00.40.08,mp4a.40.2\",RESOLUTION=1920x1080,AUDIO=\"a_high\",SUBTITLES=\"subs\"
video/1080_vp9.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=4500000,CODECS=\"vp09.02.40.10,mp4a.40.2\",RESOLUTION=1920x1080,AUDIO=\"a_high\",SUBTITLES=\"subs\"
video/1080_hdr.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=8000000,CODECS=\"vp09.00.50.08,mp4a.40.2\",RESOLUTION=3840x2160,AUDIO=\"a_high\",SUBTITLES=\"subs\"
video/2160_vp9.m3u8
";

        let rewritten = proxy.rewrite_master(
            master,
            1080,
            Some("Spanish"),
            "vp9",
            Some(&base),
            stream_user_agent(base.as_str()),
        );
        let stream_inf_lines: Vec<&str> = rewritten
            .lines()
            .filter(|l| l.starts_with("#EXT-X-STREAM-INF"))
            .collect();
        assert_eq!(stream_inf_lines.len(), 1);
        assert!(stream_inf_lines[0].contains("BANDWIDTH=3500000"));
        assert!(stream_inf_lines[0].contains("vp09.00.40.08"));

        let audio_lines: Vec<&str> = rewritten
            .lines()
            .filter(|l| l.starts_with("#EXT-X-MEDIA") && l.contains("TYPE=AUDIO"))
            .collect();
        assert_eq!(audio_lines.len(), 1);
        assert!(audio_lines[0].contains("GROUP-ID=\"a_high\""));
        assert!(audio_lines[0].contains("NAME=\"Spanish\""));
        assert!(audio_lines[0].contains(&format!("{}/h/", proxy.base_url())));
        assert!(audio_lines[0].contains("?max=0"));
        assert!(audio_lines[0].contains("DEFAULT=YES"));

        let sub_lines: Vec<&str> = rewritten
            .lines()
            .filter(|l| l.starts_with("#EXT-X-MEDIA") && l.contains("TYPE=SUBTITLES"))
            .collect();
        assert_eq!(sub_lines.len(), 1);
        assert!(sub_lines[0].contains("GROUP-ID=\"subs\""));
        assert!(sub_lines[0].contains(&format!("{}/h/", proxy.base_url())));

        let media_urls: Vec<&str> = rewritten
            .lines()
            .filter(|l| !l.starts_with('#'))
            .collect();
        assert_eq!(media_urls.len(), 1);
        assert!(media_urls[0].starts_with(&format!("{}/h/", proxy.base_url())));
        assert!(media_urls[0].ends_with("?max=0"));

        let var_id: u64 = media_urls[0]
            .strip_prefix(&format!("{}/h/", proxy.base_url()))
            .unwrap()
            .split('?')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        match proxy.get_entry(var_id) {
            Some(StreamEntry::Hls { url, .. }) => assert_eq!(
                url.as_ref(),
                "https://manifest.googlevideo.com/api/manifest/hls_playlist/video/1080_vp9.m3u8"
            ),
            _ => panic!("expected HLS entry for selected variant"),
        }
    }

    #[tokio::test]
    async fn rewrite_master_prefers_playable_h264_vp9_1080p_over_hevc_2160p() {
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let base = Url::parse("https://manifest.googlevideo.com/api/manifest/hls_playlist/master.m3u8").unwrap();
        let master = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=3500000,CODECS=\"avc1.640028,mp4a.40.2\",RESOLUTION=1920x1080
video/1080_h264.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=18000000,CODECS=\"hvc1.2.4.L153.B0,mp4a.40.2\",RESOLUTION=3840x2160
video/2160_hevc.m3u8
";

        let rewritten = proxy.rewrite_master(
            master,
            0,
            None,
            "vp9",
            Some(&base),
            stream_user_agent(base.as_str()),
        );
        let stream_inf = rewritten
            .lines()
            .find(|l| l.starts_with("#EXT-X-STREAM-INF"))
            .expect("missing STREAM-INF");
        assert!(stream_inf.contains("avc1.640028"), "got: {stream_inf}");
        assert!(stream_inf.contains("1920x1080"), "got: {stream_inf}");

        let master_with_vp9 = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=2500000,CODECS=\"avc1.640028,mp4a.40.2\",RESOLUTION=1920x1080
video/1080_h264.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3500000,CODECS=\"vp09.00.40.08,mp4a.40.2\",RESOLUTION=1920x1080
video/1080_vp9.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=18000000,CODECS=\"hev1.1.6.L153.90,mp4a.40.2\",RESOLUTION=3840x2160
video/2160_hevc.m3u8
";
        let rewritten_vp9 = proxy.rewrite_master(
            master_with_vp9,
            2160,
            None,
            "vp9",
            Some(&base),
            stream_user_agent(base.as_str()),
        );
        let stream_inf_vp9 = rewritten_vp9
            .lines()
            .find(|l| l.starts_with("#EXT-X-STREAM-INF"))
            .expect("missing STREAM-INF");
        assert!(stream_inf_vp9.contains("vp09.00.40.08"), "got: {stream_inf_vp9}");
    }

    #[tokio::test]
    async fn rewrite_playlist_rewrites_segments_and_ext_x_map() {
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let base = Url::parse("https://cdn.example.com/hls/variant/index.m3u8").unwrap();
        let playlist = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:5
#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720@0\"
#EXT-X-KEY:METHOD=AES-128,URI=\"https://keys.example.com/k\"
#EXTINF:5.0,
seg1.m4s
#EXTINF:5.0,
https://cdn.example.com/abs/seg2.m4s
#EXT-X-ENDLIST
";

        let rewritten = proxy.rewrite_playlist(
            playlist,
            0,
            Some(&base),
            stream_user_agent(base.as_str()),
        );
        let prefix = format!("{}/p/", proxy.base_url());

        let map_line = rewritten
            .lines()
            .find(|l| l.starts_with("#EXT-X-MAP:"))
            .expect("missing EXT-X-MAP");
        assert!(map_line.contains(&format!("URI=\"{prefix}")));
        assert!(map_line.contains("BYTERANGE=\"720@0\""));
        let map_uri = hls_attr(map_line, "URI").unwrap();
        let map_id: u64 = map_uri.strip_prefix(&prefix).unwrap().parse().unwrap();
        match proxy.get_entry(map_id) {
            Some(StreamEntry::Pass { url, .. }) => {
                assert_eq!(url.as_ref(), "https://cdn.example.com/hls/variant/init.mp4")
            }
            _ => panic!("expected Pass entry for init map"),
        }

        let key_line = rewritten
            .lines()
            .find(|l| l.starts_with("#EXT-X-KEY:"))
            .expect("missing EXT-X-KEY");
        assert!(key_line.contains(&format!("URI=\"{prefix}")));

        let segments: Vec<&str> = rewritten
            .lines()
            .filter(|l| !l.starts_with('#'))
            .collect();
        assert_eq!(segments.len(), 2);
        assert!(segments[0].starts_with(&prefix));
        assert!(segments[1].starts_with(&prefix));

        let seg1_id: u64 = segments[0].strip_prefix(&prefix).unwrap().parse().unwrap();
        match proxy.get_entry(seg1_id) {
            Some(StreamEntry::Pass { url, .. }) => {
                assert_eq!(url.as_ref(), "https://cdn.example.com/hls/variant/seg1.m4s")
            }
            _ => panic!("expected Pass entry for seg1"),
        }
    }

    #[tokio::test]
    async fn options_cors_preflight_and_hls_js_asset() {
        let payload = b"/* hls.js bundle */";
        let proxy = StreamProxy::start(reqwest::Client::new(), payload)
            .await
            .unwrap();

        let mut sock = TcpStream::connect(("127.0.0.1", proxy.port()))
            .await
            .unwrap();
        sock.write_all(b"OPTIONS * HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut raw_resp = Vec::new();
        sock.read_to_end(&mut raw_resp).await.unwrap();
        let text = String::from_utf8(raw_resp).unwrap();
        assert!(text.starts_with("HTTP/1.1 204 No Content\r\n"), "{text}");
        assert!(text.contains("Access-Control-Allow-Origin: *\r\n"));
        assert!(text.contains("Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\n"));
        assert!(text.contains("Access-Control-Allow-Headers: Range\r\n"));
        assert!(
            text.contains("Access-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges\r\n")
        );
        assert!(text.contains("Content-Length: 0\r\n"));
        assert!(text.contains("Connection: close\r\n"));

        let http = reqwest::Client::new();
        let asset_resp = http.get(proxy.hls_js_url()).send().await.unwrap();
        assert_eq!(asset_resp.status(), StatusCode::OK);
        assert_eq!(
            asset_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("application/javascript; charset=utf-8")
        );
        assert_eq!(
            asset_resp
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("public, max-age=86400")
        );
        assert_eq!(
            asset_resp
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("*")
        );
        assert_eq!(asset_resp.bytes().await.unwrap().as_ref(), payload);
    }

    #[tokio::test]
    #[ignore]
    async fn live_proxy_serves_youtube_hls() {
        let client = yt_core::YtClient::new(Default::default()).unwrap();
        let info = client.get_streams("dQw4w9WgXcQ").await.unwrap();
        let hls_url = info.hls_url.as_deref().expect("missing HLS manifest URL");

        let proxy = StreamProxy::start(client.http_client(), b"").await.unwrap();
        let master_local = proxy.register_hls(hls_url, 1080, None, "vp9");

        let http = reqwest::Client::new();
        let master_resp = http.get(&master_local).send().await.unwrap();
        assert_eq!(master_resp.status(), StatusCode::OK);
        assert_eq!(
            master_resp
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("*")
        );
        let master_body = master_resp.text().await.unwrap();
        let variant_url = master_body
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .expect("missing rewritten variant URL")
            .to_string();
        assert!(variant_url.starts_with(&format!("{}/h/", proxy.base_url())));

        let variant_resp = http.get(&variant_url).send().await.unwrap();
        assert_eq!(variant_resp.status(), StatusCode::OK);
        assert_eq!(
            variant_resp
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("*")
        );
        let variant_body = variant_resp.text().await.unwrap();

        let mut saw_large_segment = false;
        for seg_url in variant_body
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .take(3)
        {
            assert!(seg_url.starts_with(&format!("{}/p/", proxy.base_url())));
            let seg_resp = http.get(seg_url).send().await.unwrap();
            assert_eq!(seg_resp.status(), StatusCode::OK);
            assert_eq!(
                seg_resp
                    .headers()
                    .get("access-control-allow-origin")
                    .and_then(|v| v.to_str().ok()),
                Some("*")
            );
            let seg_bytes = seg_resp.bytes().await.unwrap();
            if seg_bytes.len() > 50 * 1024 {
                saw_large_segment = true;
                break;
            }
        }
        assert!(saw_large_segment, "expected at least 1 media segment > 50 KB");
    }

    #[tokio::test]
    async fn local_file_range_and_head() {
        let file_path = unique_temp_path("local_file.mp4");
        let _guard = TempPathGuard(file_path.clone());
        let payload = b"0123456789abcdef";
        std::fs::write(&file_path, payload).unwrap();

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let url = proxy.register_local_file(file_path, "video/mp4");
        assert!(url.starts_with(&format!("{}/local/", proxy.base_url())));

        let http = reqwest::Client::new();

        let full_resp = http.get(&url).send().await.unwrap();
        assert_eq!(full_resp.status(), StatusCode::OK);
        assert_eq!(
            full_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("video/mp4")
        );
        assert_eq!(
            full_resp
                .headers()
                .get("accept-ranges")
                .and_then(|v| v.to_str().ok()),
            Some("bytes")
        );
        assert_eq!(
            full_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some("16")
        );
        assert_eq!(
            full_resp
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("*")
        );
        assert_eq!(full_resp.bytes().await.unwrap().as_ref(), payload);

        let head_resp = http.head(&url).send().await.unwrap();
        assert_eq!(head_resp.status(), StatusCode::OK);
        assert_eq!(
            head_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some("16")
        );
        assert!(head_resp.bytes().await.unwrap().is_empty());

        let range_resp = http
            .get(&url)
            .header(RANGE, "bytes=2-5")
            .send()
            .await
            .unwrap();
        assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            range_resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some("bytes 2-5/16")
        );
        assert_eq!(
            range_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some("4")
        );
        let slice = range_resp.bytes().await.unwrap();
        assert_eq!(slice.len(), 4);
        assert_eq!(slice.as_ref(), b"2345");

        let oob_resp = http
            .get(&url)
            .header(RANGE, "bytes=9999-")
            .send()
            .await
            .unwrap();
        assert_eq!(oob_resp.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            oob_resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some("bytes */16")
        );
        assert!(oob_resp.bytes().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn offline_hls_serves_files_and_rejects_traversal() {
        let root = unique_temp_path("offline_hls");
        let _guard = TempPathGuard(root.clone());
        let bundle_dir = root.join("bundle");
        std::fs::create_dir_all(&bundle_dir).unwrap();
        std::fs::write(root.join("secret.txt"), b"secret").unwrap();

        let master_bytes = b"#EXTM3U\n#EXTINF:5.0,\nv_00001.seg\n#EXT-X-ENDLIST\n";
        let seg_bytes = b"segment-payload-data";
        std::fs::write(bundle_dir.join("master.m3u8"), master_bytes).unwrap();
        std::fs::write(bundle_dir.join("v_00001.seg"), seg_bytes).unwrap();

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let master_url = proxy.register_offline_hls(bundle_dir);
        assert!(master_url.starts_with(&format!("{}/offline/", proxy.base_url())));
        assert!(master_url.ends_with("/master.m3u8"));

        let base_offline = master_url.strip_suffix("/master.m3u8").unwrap();
        let id_str = base_offline.rsplit('/').next().unwrap();

        let http = reqwest::Client::new();

        let master_resp = http.get(&master_url).send().await.unwrap();
        assert_eq!(master_resp.status(), StatusCode::OK);
        assert_eq!(
            master_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("application/vnd.apple.mpegurl")
        );
        assert_eq!(master_resp.bytes().await.unwrap().as_ref(), master_bytes);

        let seg_url = format!("{base_offline}/v_00001.seg");
        let seg_resp = http.get(&seg_url).send().await.unwrap();
        assert_eq!(seg_resp.status(), StatusCode::OK);
        assert_eq!(
            seg_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("application/octet-stream")
        );
        assert_eq!(seg_resp.bytes().await.unwrap().as_ref(), seg_bytes);

        for bad_path in [
            format!("/offline/{id_str}/../secret.txt"),
            format!("/offline/{id_str}/..\\secret.txt"),
            format!("/offline/{id_str}/sub/v_00001.seg"),
            format!("/offline/{id_str}/"),
        ] {
            let mut sock = TcpStream::connect(("127.0.0.1", proxy.port()))
                .await
                .unwrap();
            let req = format!("GET {bad_path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            sock.write_all(req.as_bytes()).await.unwrap();
            let mut raw_resp = Vec::new();
            sock.read_to_end(&mut raw_resp).await.unwrap();
            let text = String::from_utf8(raw_resp).unwrap();
            assert!(
                text.starts_with("HTTP/1.1 404 Not Found\r\n"),
                "expected 404 for {bad_path}, got: {text}"
            );
        }
    }

    #[tokio::test]
    async fn local_and_file_handlers_serve_vtt_with_utf8_mime_and_cors() {
        let dir = unique_temp_path("vtt_dir");
        let _guard = TempPathGuard(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();
        let vtt_path = dir.join("captions.vtt");
        let vtt_body = b"WEBVTT\n\n00:00:00.000 --> 00:00:02.000\nHello world\n";
        std::fs::write(&vtt_path, vtt_body).unwrap();

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let local_url = proxy.register_local_file(vtt_path, "");
        let file_url = local_url.replace("/local/", "/file/");
        let offline_url = proxy
            .register_offline_hls(dir)
            .replace("/master.m3u8", "/captions.vtt");

        let http = reqwest::Client::new();
        for url in [local_url, file_url, offline_url] {
            let resp = http.get(&url).send().await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            assert_eq!(
                resp.headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok()),
                Some("text/vtt; charset=utf-8")
            );
            assert_eq!(
                resp.headers()
                    .get("access-control-allow-origin")
                    .and_then(|v| v.to_str().ok()),
                Some("*")
            );
            assert_eq!(resp.bytes().await.unwrap().as_ref(), vtt_body);
        }
    }

    #[tokio::test]
    async fn pass_eviction_preserves_long_lived_entries() {
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let hls_url = proxy.register_hls("https://example.com/master.m3u8", 1080, None, "vp9");
        let cap_url = proxy.register_caption("https://example.com/cap.vtt");
        let local_url = proxy.register_local_file(PathBuf::from("video.mp4"), "video/mp4");
        let offline_url = proxy.register_offline_hls(PathBuf::from("offline_dir"));

        for i in 0..(MAX_REGISTRY_ENTRIES + 500) {
            let _ = proxy.register_pass(&format!("https://example.com/seg_{i}.ts"));
        }

        let extract_id = |u: &str, prefix: &str| -> u64 {
            u.split(prefix)
                .nth(1)
                .unwrap()
                .split(['?', '/'])
                .next()
                .unwrap()
                .parse()
                .unwrap()
        };

        assert!(proxy.get_entry(extract_id(&hls_url, "/h/")).is_some());
        assert!(proxy.get_entry(extract_id(&cap_url, "/c/")).is_some());
        assert!(proxy.get_entry(extract_id(&local_url, "/local/")).is_some());
        assert!(proxy.get_entry(extract_id(&offline_url, "/offline/")).is_some());
    }

    #[tokio::test]
    async fn rewrite_master_scores_fps_matches_audio_lang_and_sets_default() {
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let base = Url::parse("https://manifest.googlevideo.com/master.m3u8").unwrap();
        let master = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"ag\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,AUTOSELECT=YES,URI=\"a_en.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"ag\",NAME=\"Spanish\",LANGUAGE=\"es\",DEFAULT=NO,AUTOSELECT=NO,URI=\"a_es.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=3000000,CODECS=\"vp09.00.40.08\",RESOLUTION=1920x1080,FRAME-RATE=30,AUDIO=\"ag\"
v30.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2900000,CODECS=\"avc1.64002a\",RESOLUTION=1920x1080,FRAME-RATE=59.94,AUDIO=\"ag\"
v60.m3u8
";
        let rewritten_auto = proxy.rewrite_master(
            master,
            1080,
            Some("Spanish"),
            "",
            Some(&base),
            stream_user_agent(base.as_str()),
        );
        let stream_inf_auto = rewritten_auto
            .lines()
            .find(|l| l.starts_with("#EXT-X-STREAM-INF"))
            .unwrap();
        assert!(stream_inf_auto.contains("FRAME-RATE=59.94"), "{stream_inf_auto}");

        let rewritten_vp9 = proxy.rewrite_master(
            master,
            1080,
            Some("Spanish"),
            "vp9",
            Some(&base),
            stream_user_agent(base.as_str()),
        );
        let stream_inf_vp9 = rewritten_vp9
            .lines()
            .find(|l| l.starts_with("#EXT-X-STREAM-INF"))
            .unwrap();
        assert!(stream_inf_vp9.contains("vp09.00.40.08"), "{stream_inf_vp9}");

        let rewritten_by_code = proxy.rewrite_master(
            master,
            1080,
            Some("es-MX"),
            "vp9",
            Some(&base),
            stream_user_agent(base.as_str()),
        );
        let audio_line = rewritten_by_code
            .lines()
            .find(|l| l.starts_with("#EXT-X-MEDIA"))
            .unwrap();
        assert!(audio_line.contains("NAME=\"Spanish\""), "{audio_line}");
        assert!(audio_line.contains("DEFAULT=YES"), "{audio_line}");
        assert!(audio_line.contains("AUTOSELECT=YES"), "{audio_line}");
    }

    #[tokio::test]
    async fn rewrite_playlist_keeps_stable_segment_urls_across_live_reloads() {
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let base = Url::parse("https://manifest.googlevideo.com/api/manifest/hls_playlist/index.m3u8").unwrap();
        let playlist_1 = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:2
#EXT-X-MEDIA-SEQUENCE:100
#EXT-X-MAP:URI=\"https://cdn.example.com/init.mp4\"
#EXTINF:2.0,
https://cdn.example.com/seg/100.ts
#EXTINF:2.0,
https://cdn.example.com/seg/101.ts
#EXTINF:2.0,
https://cdn.example.com/seg/102.ts
";
        let playlist_2 = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:2
#EXT-X-MEDIA-SEQUENCE:101
#EXT-X-MAP:URI=\"https://cdn.example.com/init.mp4\"
#EXTINF:2.0,
https://cdn.example.com/seg/101.ts
#EXTINF:2.0,
https://cdn.example.com/seg/102.ts
#EXTINF:2.0,
https://cdn.example.com/seg/103.ts
";

        let r1 = proxy.rewrite_playlist(playlist_1, 0, Some(&base), stream_user_agent(base.as_str()));
        let r2 = proxy.rewrite_playlist(playlist_2, 0, Some(&base), stream_user_agent(base.as_str()));

        let map1 = hls_attr(
            r1.lines().find(|l| l.starts_with("#EXT-X-MAP:")).unwrap(),
            "URI",
        )
        .unwrap();
        let map2 = hls_attr(
            r2.lines().find(|l| l.starts_with("#EXT-X-MAP:")).unwrap(),
            "URI",
        )
        .unwrap();
        assert_eq!(map1, map2);

        let segs1: Vec<&str> = r1.lines().filter(|l| !l.starts_with('#')).collect();
        let segs2: Vec<&str> = r2.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(segs1.len(), 3);
        assert_eq!(segs2.len(), 3);
        assert_eq!(segs2[0], segs1[1]);
        assert_eq!(segs2[1], segs1[2]);
        assert_ne!(segs2[2], segs1[0]);
        assert_ne!(segs2[2], segs1[1]);
        assert_ne!(segs2[2], segs1[2]);
    }

    #[tokio::test]
    async fn pass_eviction_keeps_recently_touched_entries_and_syncs_index() {
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let init_url = "https://cdn.example.com/init.mp4";
        let initial_proxy_url = proxy.register_pass(init_url);
        let extract_id = |u: &str| -> u64 { u.rsplit('/').next().unwrap().parse().unwrap() };
        let initial_id = extract_id(&initial_proxy_url);

        for i in 0..(MAX_REGISTRY_ENTRIES + 500) {
            if i == MAX_REGISTRY_ENTRIES - 50 {
                let touched = proxy.register_pass(init_url);
                assert_eq!(touched, initial_proxy_url);
            }
            let _ = proxy.register_pass(&format!("https://cdn.example.com/seg_{i}.ts"));
        }

        assert_eq!(proxy.register_pass(init_url), initial_proxy_url);
        match proxy.get_entry(initial_id) {
            Some(StreamEntry::Pass { url, .. }) => assert_eq!(url.as_ref(), init_url),
            _ => panic!("expected touched init entry to remain active"),
        }

        let reg = proxy.registry.read();
        assert_eq!(reg.pass.len(), reg.pass_by_url.len());
        assert!(reg.pass.len() <= MAX_REGISTRY_ENTRIES);
    }

    #[tokio::test]
    async fn serve_playlist_rejects_non_extm3u_upstream_with_502() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let server_task = tokio::spawn(async move {
            for _ in 0..=MAX_RETRIES {
                if let Ok((mut sock, _)) = upstream.accept().await {
                    let mut req_buf = [0u8; 1024];
                    let _ = sock.read(&mut req_buf).await;
                    let body = "<html>upstream error</html>";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.flush().await;
                }
            }
        });

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let url = proxy.register_hls(
            &format!("http://127.0.0.1:{upstream_port}/bad.m3u8"),
            1080,
            None,
            "vp9",
        );

        let resp = reqwest::Client::new().get(&url).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        server_task.abort();
    }

    #[tokio::test]
    async fn clear_remote_entries_keeps_local_entries_and_drops_remote_ones() {
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let extract_id = |url: &str, marker: &str| -> u64 {
            url.split(marker)
                .nth(1)
                .unwrap()
                .split(['/', '?'])
                .next()
                .unwrap()
                .parse()
                .unwrap()
        };

        let local_url = proxy.register_local_file(PathBuf::from("offline_video.mp4"), "");
        let local_id = extract_id(&local_url, "/local/");
        let offline_url = proxy.register_offline_hls(PathBuf::from("offline_hls_dir"));
        let offline_id = extract_id(&offline_url, "/offline/");

        let hls_url = proxy.register_hls("https://manifest.googlevideo.com/master.m3u8", 1080, None, "vp9");
        let hls_id = extract_id(&hls_url, "/h/");
        let stream_url = proxy.register_stream(
            "https://rr1.googlevideo.com/videoplayback?id=1",
            Some(1024),
            "video/mp4",
        );
        let stream_id = extract_id(&stream_url, "/s/");
        let caption_url = proxy.register_caption("https://www.youtube.com/api/timedtext?v=1");
        let caption_id = extract_id(&caption_url, "/c/");
        let pass_url = proxy.register_pass("https://cdn.example.com/seg.ts");
        let pass_id = extract_id(&pass_url, "/p/");

        proxy.clear_remote_entries();

        assert!(matches!(
            proxy.get_entry(local_id),
            Some(StreamEntry::LocalFile { .. })
        ));
        assert!(matches!(
            proxy.get_entry(offline_id),
            Some(StreamEntry::LocalDir { .. })
        ));
        assert!(proxy.get_entry(hls_id).is_none());
        assert!(proxy.get_entry(stream_id).is_none());
        assert!(proxy.get_entry(caption_id).is_none());
        assert!(proxy.get_entry(pass_id).is_none());

        let reg = proxy.registry.read();
        assert!(reg.hls_by_url.is_empty());
        assert!(reg.pass.is_empty());
        assert!(reg.pass_by_url.is_empty());
    }

    async fn read_http_request_head(sock: &mut TcpStream) -> (String, Option<String>) {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = sock.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let head = String::from_utf8_lossy(&buf);
        let path = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("")
            .to_string();
        let ua = head.lines().find_map(|l| {
            let (name, val) = l.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("user-agent")
                .then(|| val.trim().to_string())
        });
        (path, ua)
    }

    #[tokio::test]
    async fn visionos_ua_propagates_to_sub_playlists_and_segments_without_c_param() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let recorded = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
        let recorded_srv = Arc::clone(&recorded);
        let server_task = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = upstream.accept().await.unwrap();
                let (path, ua) = read_http_request_head(&mut sock).await;
                recorded_srv.lock().push((path.clone(), ua));
                let (content_type, body): (&str, &[u8]) = match path.as_str() {
                    "/master.m3u8" => (
                        "application/vnd.apple.mpegurl",
                        b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2000000,CODECS=\"avc1.640028\",RESOLUTION=1920x1080\nsub/video.m3u8\n",
                    ),
                    "/sub/video.m3u8" => (
                        "application/vnd.apple.mpegurl",
                        b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg0.m4s\n#EXT-X-ENDLIST\n",
                    ),
                    "/sub/seg0.m4s" => ("video/mp4", b"segment-bytes"),
                    _ => ("text/plain", b"not found"),
                };
                let status = if matches!(
                    path.as_str(),
                    "/master.m3u8" | "/sub/video.m3u8" | "/sub/seg0.m4s"
                ) {
                    "200 OK"
                } else {
                    "404 Not Found"
                };
                let resp_head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                sock.write_all(resp_head.as_bytes()).await.unwrap();
                sock.write_all(body).await.unwrap();
                sock.flush().await.unwrap();
            }
        });

        let vision_ua = yt_core::StreamSource::VisionOs.user_agent();
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let master_url = proxy.register_hls_with_ua(
            &format!("http://127.0.0.1:{upstream_port}/master.m3u8"),
            1080,
            None,
            "vp9",
            vision_ua,
        );

        let http = reqwest::Client::new();
        let master_body = http.get(&master_url).send().await.unwrap().text().await.unwrap();
        let variant_url = master_body
            .lines()
            .find(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .unwrap()
            .trim()
            .to_string();
        assert!(variant_url.starts_with(&format!("{}/h/", proxy.base_url())));

        let variant_body = http.get(&variant_url).send().await.unwrap().text().await.unwrap();
        let seg_url = variant_body
            .lines()
            .find(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .unwrap()
            .trim()
            .to_string();
        assert!(seg_url.starts_with(&format!("{}/p/", proxy.base_url())));

        let seg_bytes = http.get(&seg_url).send().await.unwrap().bytes().await.unwrap();
        assert_eq!(seg_bytes.as_ref(), b"segment-bytes");
        server_task.await.unwrap();

        let seen = recorded.lock().clone();
        assert_eq!(seen.len(), 3);
        for (path, ua) in seen {
            assert_eq!(
                ua.as_deref(),
                Some(vision_ua),
                "unexpected User-Agent for {path}"
            );
        }
    }

    #[tokio::test]
    async fn serve_stream_returns_403_without_sending_206_on_upstream_403() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream.accept().await else {
                    break;
                };
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let _ = read_http_request_head(&mut sock).await;
                let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            }
        });

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let target_url = format!("http://127.0.0.1:{upstream_port}/videoplayback");
        let id = proxy.insert_entry(StreamEntry::Stream {
            ua: stream_user_agent(&target_url),
            url: target_url,
            len: Some(1024),
            mime: "video/mp4".to_string(),
        });
        let local_url = format!("{}/s/{id}", proxy.base_url());

        let resp = reqwest::Client::new()
            .get(&local_url)
            .header(RANGE, "bytes=0-511")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server_task.abort();
    }

    #[tokio::test]
    async fn serve_pass_does_not_retry_403_and_returns_403() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream.accept().await else {
                    break;
                };
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let _ = read_http_request_head(&mut sock).await;
                let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            }
        });

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let pass_url = proxy.register_pass(&format!("http://127.0.0.1:{upstream_port}/seg.m4s"));

        let resp = reqwest::Client::new().get(&pass_url).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server_task.abort();
    }

    #[tokio::test]
    async fn serve_playlist_audio_only_serves_audio_sub_playlist_and_falls_back_to_lowest() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream.accept().await else {
                    break;
                };
                let (path, _) = read_http_request_head(&mut sock).await;
                let (status, body) = match path.as_str() {
                    "/master_with_audio.m3u8" => (
                        "200 OK",
                        "#EXTM3U\n\
                         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio/en.m3u8\"\n\
                         #EXT-X-STREAM-INF:BANDWIDTH=3000000,CODECS=\"avc1.640028\",RESOLUTION=1920x1080,AUDIO=\"aud\"\n\
                         v1080.m3u8\n",
                    ),
                    "/audio/en.m3u8" => (
                        "200 OK",
                        "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\naudio0.m4s\n#EXT-X-ENDLIST\n",
                    ),
                    "/master_muxed_only.m3u8" => (
                        "200 OK",
                        "#EXTM3U\n\
                         #EXT-X-STREAM-INF:BANDWIDTH=3000000,CODECS=\"avc1.640028\",RESOLUTION=1920x1080\n\
                         v1080.m3u8\n\
                         #EXT-X-STREAM-INF:BANDWIDTH=400000,CODECS=\"avc1.4d4015\",RESOLUTION=256x144\n\
                         v144.m3u8\n",
                    ),
                    _ => ("404 Not Found", ""),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            }
        });

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let http = reqwest::Client::new();

        let audio_master = proxy.register_hls_with_options(
            &format!("http://127.0.0.1:{upstream_port}/master_with_audio.m3u8"),
            1080,
            Some("en"),
            "vp9",
            true,
            yt_core::StreamSource::VisionOs.user_agent(),
        );
        let audio_body = http
            .get(&audio_master)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(audio_body.starts_with("#EXTM3U"));
        assert!(!audio_body.contains("#EXT-X-STREAM-INF"));
        assert!(audio_body.contains(&format!("{}/p/", proxy.base_url())));

        let fallback_master = proxy.register_hls_with_options(
            &format!("http://127.0.0.1:{upstream_port}/master_muxed_only.m3u8"),
            1080,
            None,
            "vp9",
            true,
            yt_core::StreamSource::VisionOs.user_agent(),
        );
        let fallback_body = http
            .get(&fallback_master)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(fallback_body.contains("RESOLUTION=256x144"));
        assert!(!fallback_body.contains("RESOLUTION=1920x1080"));
        server_task.abort();
    }

    #[tokio::test]
    async fn serve_playlist_audio_only_prefers_highest_numeric_group_id() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream.accept().await else {
                    break;
                };
                let (path, _) = read_http_request_head(&mut sock).await;
                let (status, body) = match path.as_str() {
                    "/master.m3u8" => (
                        "200 OK",
                        "#EXTM3U\n\
                         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"233\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio/233.m3u8\"\n\
                         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"234\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio/234.m3u8\"\n\
                         #EXT-X-STREAM-INF:BANDWIDTH=3000000,CODECS=\"avc1.640028\",RESOLUTION=1920x1080,AUDIO=\"234\"\n\
                         v1080.m3u8\n",
                    ),
                    "/audio/233.m3u8" => (
                        "200 OK",
                        "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nlow_233.m4s\n#EXT-X-ENDLIST\n",
                    ),
                    "/audio/234.m3u8" => (
                        "200 OK",
                        "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nhigh_234.m4s\n#EXT-X-ENDLIST\n",
                    ),
                    _ => ("404 Not Found", ""),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            }
        });

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let http = reqwest::Client::new();

        for audio_opt in [None, Some("en")] {
            let url = proxy.register_hls_with_options(
                &format!("http://127.0.0.1:{upstream_port}/master.m3u8"),
                1080,
                audio_opt,
                "vp9",
                true,
                yt_core::StreamSource::VisionOs.user_agent(),
            );
            let body = http.get(&url).send().await.unwrap().text().await.unwrap();
            assert!(body.starts_with("#EXTM3U"));
            assert!(!body.contains("#EXT-X-STREAM-INF"));
            let seg_url = body
                .lines()
                .find(|l| l.contains("/p/"))
                .expect("expected proxied audio segment URL");
            let seg_id: u64 = seg_url
                .strip_prefix(&format!("{}/p/", proxy.base_url()))
                .unwrap()
                .parse()
                .unwrap();
            match proxy.get_entry(seg_id) {
                Some(StreamEntry::Pass { url, .. }) => {
                    assert!(url.ends_with("/audio/high_234.m4s"), "got {url}");
                }
                _ => panic!("expected Pass entry for segment"),
            }
        }
        server_task.abort();
    }

    #[test]
    fn long_lived_eviction_preserves_local_entries_and_evicts_oldest_remote() {
        let mut reg = Registry::new();
        let local_file_id = reg.insert(StreamEntry::LocalFile {
            path: PathBuf::from("local.mp4"),
            mime: "video/mp4".into(),
        });
        let local_dir_id = reg.insert(StreamEntry::LocalDir {
            dir: PathBuf::from("local_hls"),
        });

        let first_hls_url: Arc<str> = Arc::from("https://manifest.googlevideo.com/0.m3u8");
        let first_hls_id = reg.insert(StreamEntry::Hls {
            url: Arc::clone(&first_hls_url),
            ua: "ua",
        });
        for i in 1..MAX_LONG_LIVED_REMOTE {
            let entry = match i % 3 {
                0 => StreamEntry::Hls {
                    url: Arc::from(format!("https://manifest.googlevideo.com/{i}.m3u8")),
                    ua: "ua",
                },
                1 => StreamEntry::Stream {
                    url: format!("https://rr1.googlevideo.com/videoplayback?id={i}"),
                    len: Some(100),
                    mime: "video/mp4".into(),
                    ua: "ua",
                },
                _ => StreamEntry::Caption {
                    url: format!("https://www.youtube.com/api/timedtext?v={i}"),
                },
            };
            reg.insert(entry);
        }
        let newest_id = reg.insert(StreamEntry::Caption {
            url: "https://www.youtube.com/api/timedtext?v=newest".into(),
        });

        assert!(matches!(
            reg.get(local_file_id),
            Some(StreamEntry::LocalFile { .. })
        ));
        assert!(matches!(
            reg.get(local_dir_id),
            Some(StreamEntry::LocalDir { .. })
        ));
        assert!(reg.get(first_hls_id).is_none());
        assert!(!reg.hls_by_url.contains_key(&first_hls_url));
        assert!(reg.get(newest_id).is_some());
        assert!(reg.long_lived_seq.len() <= MAX_LONG_LIVED_REMOTE);
    }

    #[test]
    fn long_lived_lru_refresh_protects_active_stream_and_caption_entries() {
        let mut reg = Registry::new();
        let active_stream_id = reg.insert(StreamEntry::Stream {
            url: "https://rr1.googlevideo.com/videoplayback?id=active".into(),
            len: Some(1024),
            mime: "video/mp4".into(),
            ua: "ua",
        });
        let active_caption_id = reg.insert(StreamEntry::Caption {
            url: "https://www.youtube.com/api/timedtext?v=active".into(),
        });
        let stale_stream_id = reg.insert(StreamEntry::Stream {
            url: "https://rr1.googlevideo.com/videoplayback?id=stale".into(),
            len: Some(1024),
            mime: "video/mp4".into(),
            ua: "ua",
        });
        for i in 3..MAX_LONG_LIVED_REMOTE {
            reg.insert(StreamEntry::Caption {
                url: format!("https://www.youtube.com/api/timedtext?v={i}"),
            });
        }
        assert!(reg.get(active_stream_id).is_some());
        assert!(reg.get(active_caption_id).is_some());

        let _trigger = reg.insert(StreamEntry::Caption {
            url: "https://www.youtube.com/api/timedtext?v=trigger".into(),
        });

        assert!(reg.get(active_stream_id).is_some());
        assert!(reg.get(active_caption_id).is_some());
        assert!(reg.get(stale_stream_id).is_none());
    }

    #[tokio::test]
    async fn rewrite_master_h264_fallback_beats_60fps_vp9_and_drops_higher_non_h264_rungs() {
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let base = Url::parse("https://manifest.googlevideo.com/master.m3u8").unwrap();
        let master = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"ag\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"a_en.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=12000000,CODECS=\"vp09.00.50.08\",RESOLUTION=3840x2160,FRAME-RATE=60,AUDIO=\"ag\"
v2160_vp9.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=7000000,CODECS=\"av01.0.12M.08\",RESOLUTION=2560x1440,FRAME-RATE=60,AUDIO=\"ag\"
v1440_av1.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=4000000,CODECS=\"vp09.00.41.08\",RESOLUTION=1920x1080,FRAME-RATE=60,AUDIO=\"ag\"
v1080_60_vp9.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2600000,CODECS=\"avc1.640028\",RESOLUTION=1920x1080,FRAME-RATE=30,AUDIO=\"ag\"
v1080_30_h264.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2000000,CODECS=\"vp09.00.31.08\",RESOLUTION=1280x720,FRAME-RATE=60,AUDIO=\"ag\"
v720_60_vp9.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1400000,CODECS=\"avc1.4d401f\",RESOLUTION=1280x720,FRAME-RATE=30,AUDIO=\"ag\"
v720_30_h264.m3u8
";

        let rewritten = proxy.rewrite_master(
            master,
            0,
            None,
            "h264",
            Some(&base),
            stream_user_agent(base.as_str()),
        );
        let rungs: Vec<&str> = rewritten
            .lines()
            .filter(|l| l.starts_with("#EXT-X-STREAM-INF"))
            .collect();
        assert_eq!(rungs.len(), 2, "got rungs: {rungs:?}");
        assert!(rungs[0].contains("1920x1080") && rungs[0].contains("avc1.640028"));
        assert!(rungs[1].contains("1280x720") && rungs[1].contains("avc1.4d401f"));

        let vp9_only_master = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=4000000,CODECS=\"vp09.00.41.08\",RESOLUTION=1920x1080,FRAME-RATE=60
v1080_60_vp9.m3u8
";
        let fallback = proxy.rewrite_master(
            vp9_only_master,
            0,
            None,
            "h264",
            Some(&base),
            stream_user_agent(base.as_str()),
        );
        assert!(fallback.contains("vp09.00.41.08"));
    }

    #[tokio::test]
    async fn rewrite_master_keeps_consistent_codec_family_and_audio_language_across_abr_rungs() {
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let base = Url::parse("https://manifest.googlevideo.com/master.m3u8").unwrap();
        let master = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a_multi\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"a_en.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a_multi\",NAME=\"Spanish\",LANGUAGE=\"es\",DEFAULT=NO,URI=\"a_es.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a_en_only\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"a_low_en.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=3200000,CODECS=\"avc1.64002a\",RESOLUTION=1920x1080,FRAME-RATE=60,AUDIO=\"a_multi\"
v1080_h264.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3100000,CODECS=\"vp09.00.40.08\",RESOLUTION=1920x1080,FRAME-RATE=30,AUDIO=\"a_multi\"
v1080_vp9.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1800000,CODECS=\"vp09.00.31.08\",RESOLUTION=1280x720,FRAME-RATE=30,AUDIO=\"a_multi\"
v720_vp9.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1500000,CODECS=\"avc1.4d401f\",RESOLUTION=1280x720,FRAME-RATE=30,AUDIO=\"a_multi\"
v720_h264.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=500000,CODECS=\"avc1.4d401e\",RESOLUTION=640x360,FRAME-RATE=30,AUDIO=\"a_en_only\"
v360_en_only.m3u8
";

        let rewritten = proxy.rewrite_master(
            master,
            1080,
            Some("Spanish"),
            "",
            Some(&base),
            stream_user_agent(base.as_str()),
        );
        let rungs: Vec<&str> = rewritten
            .lines()
            .filter(|l| l.starts_with("#EXT-X-STREAM-INF"))
            .collect();
        assert_eq!(rungs.len(), 2, "got rungs: {rungs:?}");
        assert!(rungs[0].contains("1920x1080") && rungs[0].contains("avc1.64002a"));
        assert!(rungs[1].contains("1280x720") && rungs[1].contains("avc1.4d401f"));
        assert!(!rewritten.contains("a_en_only"));

        let audio_lines: Vec<&str> = rewritten
            .lines()
            .filter(|l| l.starts_with("#EXT-X-MEDIA") && l.contains("TYPE=AUDIO"))
            .collect();
        assert_eq!(audio_lines.len(), 1);
        assert!(audio_lines[0].contains("NAME=\"Spanish\""));
    }

    #[tokio::test]
    async fn keep_alive_serves_two_requests_and_style_css_asset() {
        let js = b"/* js */";
        let css = b"body { color: #fff; }";
        let proxy = StreamProxy::start_with_assets(
            StreamHttpClients::single(reqwest::Client::new()),
            js,
            css,
        )
        .await
        .unwrap();

        let mut sock = TcpStream::connect(("127.0.0.1", proxy.port()))
            .await
            .unwrap();
        sock.write_all(
            b"GET /assets/hls.min.js HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n\
              GET /assets/style.css HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        let mut raw = Vec::new();
        sock.read_to_end(&mut raw).await.unwrap();
        let text = String::from_utf8(raw).unwrap();
        assert!(text.contains("application/javascript; charset=utf-8"), "{text}");
        assert!(text.contains("Connection: keep-alive\r\n"), "{text}");
        assert!(text.contains("text/css; charset=utf-8"), "{text}");
        assert!(text.contains("Cache-Control: public, max-age=86400\r\n"), "{text}");
        assert!(text.ends_with("body { color: #fff; }"), "{text}");

        let resp = reqwest::Client::new()
            .get(proxy.style_css_url())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
            Some("text/css; charset=utf-8")
        );
        assert_eq!(resp.bytes().await.unwrap().as_ref(), css);
    }

    #[tokio::test]
    async fn register_hls_with_options_and_manifest_skips_upstream_fetch() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream.accept().await else {
                    break;
                };
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let _ = read_http_request_head(&mut sock).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let url = format!("http://127.0.0.1:{upstream_port}/master.m3u8");
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2000000,CODECS=\"avc1.640028\",RESOLUTION=1280x720\nvideo/720.m3u8\n";
        let local_url = proxy.register_hls_with_options_and_manifest(
            &url,
            720,
            None,
            "h264",
            false,
            yt_core::StreamSource::VisionOs.user_agent(),
            Some((url.clone(), master.to_string())),
        );

        let body = reqwest::Client::new()
            .get(&local_url)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(body.starts_with("#EXTM3U"), "{body}");
        assert!(body.contains(&format!("{}/h/", proxy.base_url())), "{body}");
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        server_task.abort();
    }

    #[tokio::test]
    async fn serve_stream_pipelines_multi_chunk_exact_bytes() {
        fn byte_at(i: u64) -> u8 {
            ((i.wrapping_mul(31).wrapping_add(17)) & 0xFF) as u8
        }

        let total = FIRST_CHUNK + CHUNK + 12_345;
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let ranges = Arc::new(parking_lot::Mutex::new(Vec::<(u64, u64)>::new()));
        let ranges_srv = Arc::clone(&ranges);

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream.accept().await else {
                    break;
                };
                let ranges_conn = Arc::clone(&ranges_srv);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 1024];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let head = String::from_utf8_lossy(&buf);
                    let range_hdr = head.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim().eq_ignore_ascii_case("range").then(|| v.trim())
                    });
                    let Some((start, end)) = range_hdr
                        .and_then(|v| v.strip_prefix("bytes="))
                        .and_then(|v| v.split_once('-'))
                        .and_then(|(s, e)| Some((s.parse::<u64>().ok()?, e.parse::<u64>().ok()?)))
                    else {
                        let _ = sock
                            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    };
                    let end = end.min(total - 1);
                    ranges_conn.lock().push((start, end));
                    let len = end - start + 1;
                    let resp_head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
                    );
                    if sock.write_all(resp_head.as_bytes()).await.is_err() {
                        return;
                    }
                    let mut payload = Vec::with_capacity(len as usize);
                    for i in start..=end {
                        payload.push(byte_at(i));
                    }
                    let _ = sock.write_all(&payload).await;
                    let _ = sock.flush().await;
                });
            }
        });

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let target_url = format!("http://127.0.0.1:{upstream_port}/videoplayback");
        let id = proxy.insert_entry(StreamEntry::Stream {
            ua: stream_user_agent(&target_url),
            url: target_url,
            len: Some(total),
            mime: "video/mp4".to_string(),
        });
        let local_url = format!("{}/s/{id}", proxy.base_url());

        let resp = reqwest::Client::new().get(&local_url).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.bytes().await.unwrap();
        assert_eq!(body.len() as u64, total);
        for (idx, &actual) in body.iter().enumerate() {
            assert_eq!(actual, byte_at(idx as u64), "mismatch at byte {idx}");
        }

        let recorded = ranges.lock().clone();
        assert_eq!(
            recorded,
            vec![
                (0, FIRST_CHUNK - 1),
                (FIRST_CHUNK, FIRST_CHUNK + CHUNK - 1),
                (FIRST_CHUNK + CHUNK, total - 1),
            ]
        );
        server_task.abort();
    }

    #[tokio::test]
    async fn rewrite_master_preserves_multi_rung_abr_ladder_and_strips_dangling_audio() {
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let base = Url::parse("https://manifest.googlevideo.com/master.m3u8").unwrap();
        let master = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a_main\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio/en.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=8000000,CODECS=\"vp09.00.50.08\",RESOLUTION=3840x2160,AUDIO=\"a_main\"
v2160.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3500000,CODECS=\"vp09.00.40.08\",RESOLUTION=1920x1080,AUDIO=\"a_main\"
v1080_vp9.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2500000,CODECS=\"avc1.640028\",RESOLUTION=1920x1080,AUDIO=\"a_main\"
v1080_h264.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1800000,CODECS=\"vp09.00.31.08\",RESOLUTION=1280x720,AUDIO=\"a_main\"
v720_vp9.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1500000,CODECS=\"avc1.4d401f\",RESOLUTION=1280x720,AUDIO=\"a_main\"
v720_h264.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=900000,CODECS=\"avc1.4d401e\",RESOLUTION=854x480,AUDIO=\"missing_grp\"
v480.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=500000,CODECS=\"avc1.4d401e\",RESOLUTION=640x360,AUDIO=\"a_main\"
v360.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=150000,CODECS=\"avc1.4d400c\",RESOLUTION=256x144,AUDIO=\"a_main\"
v144.m3u8
";

        let capped = proxy.rewrite_master(
            master,
            1080,
            None,
            "vp9",
            Some(&base),
            stream_user_agent(base.as_str()),
        );
        let rungs: Vec<&str> = capped
            .lines()
            .filter(|l| l.starts_with("#EXT-X-STREAM-INF"))
            .collect();
        assert_eq!(rungs.len(), 5, "got rungs: {rungs:?}");
        assert!(rungs[0].contains("1920x1080") && rungs[0].contains("vp09"));
        assert!(rungs[1].contains("1280x720") && rungs[1].contains("vp09"));
        assert!(rungs[2].contains("854x480") && !rungs[2].contains("AUDIO="));
        assert!(rungs[3].contains("640x360") && rungs[3].contains("AUDIO=\"a_main\""));
        assert!(rungs[4].contains("256x144"));

        let audio_lines: Vec<&str> = capped
            .lines()
            .filter(|l| l.starts_with("#EXT-X-MEDIA"))
            .collect();
        assert_eq!(audio_lines.len(), 1);

        let auto = proxy.rewrite_master(
            master,
            0,
            None,
            "vp9",
            Some(&base),
            stream_user_agent(base.as_str()),
        );
        let auto_rungs: Vec<&str> = auto
            .lines()
            .filter(|l| l.starts_with("#EXT-X-STREAM-INF"))
            .collect();
        assert_eq!(auto_rungs.len(), 6);
        assert!(auto_rungs[0].contains("3840x2160"));
    }

    #[tokio::test]
    async fn hls_manifest_cache_is_non_destructive_until_cleared() {
        use std::sync::atomic::AtomicUsize;

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream.accept().await else {
                    break;
                };
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let _ = read_http_request_head(&mut sock).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let url = format!("http://127.0.0.1:{upstream_port}/master.m3u8");
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2000000,CODECS=\"avc1.640028\",RESOLUTION=1280x720\nvideo/720.m3u8\n";
        let local_url = proxy.register_hls_with_options_and_manifest(
            &url,
            720,
            None,
            "h264",
            false,
            yt_core::StreamSource::VisionOs.user_agent(),
            Some((url.clone(), master.to_string())),
        );

        let http = reqwest::Client::new();
        let head_resp = http.head(&local_url).send().await.unwrap();
        assert_eq!(head_resp.status(), StatusCode::OK);

        let first_get = http.get(&local_url).send().await.unwrap();
        assert_eq!(first_get.status(), StatusCode::OK);
        assert!(first_get.text().await.unwrap().contains("#EXTM3U"));

        let second_get = http.get(&local_url).send().await.unwrap();
        assert_eq!(second_get.status(), StatusCode::OK);
        assert!(second_get.text().await.unwrap().contains("#EXTM3U"));
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        proxy.clear_remote_entries();
        let after_clear = http.get(&local_url).send().await.unwrap();
        assert_eq!(after_clear.status(), StatusCode::NOT_FOUND);
        server_task.abort();
    }

    #[tokio::test]
    async fn pass_entry_read_refreshes_last_used_and_survives_lru_eviction() {
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let extract_id = |u: &str| -> u64 { u.rsplit('/').next().unwrap().parse().unwrap() };

        let active_url = "https://cdn.example.com/early_active.m4s";
        let stale_url = "https://cdn.example.com/early_stale.m4s";
        let active_id = extract_id(&proxy.register_pass(active_url));
        let stale_id = extract_id(&proxy.register_pass(stale_url));

        for i in 0..(MAX_REGISTRY_ENTRIES - 10) {
            let _ = proxy.register_pass(&format!("https://cdn.example.com/seg_{i}.m4s"));
        }

        assert!(proxy.get_entry(active_id).is_some());

        for i in 0..100 {
            let _ = proxy.register_pass(&format!("https://cdn.example.com/overflow_{i}.m4s"));
        }

        match proxy.get_entry(active_id) {
            Some(StreamEntry::Pass { url, .. }) => assert_eq!(url.as_ref(), active_url),
            _ => panic!("expected actively read /p/ entry to survive LRU eviction"),
        }
        assert!(proxy.get_entry(stale_id).is_none());

        let reg = proxy.registry.read();
        assert_eq!(reg.pass.len(), reg.pass_by_url.len());
        assert!(reg.pass.len() <= MAX_REGISTRY_ENTRIES);
    }

    #[tokio::test]
    async fn pinned_ip_family_fast_failover_timeout_and_epoch_bypass() {
        use std::sync::atomic::AtomicUsize;

        let clients = yt_core::build_stream_http_clients(&yt_core::ClientConfig::default(), None)
            .unwrap();
        let proxy = StreamProxy::start_with_clients(clients.clone(), b"")
            .await
            .unwrap();

        let stall_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stall_port = stall_listener.local_addr().unwrap().port();
        let stall_hits = Arc::new(AtomicUsize::new(0));
        let stall_hits_srv = Arc::clone(&stall_hits);
        let stall_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = stall_listener.accept().await else {
                    break;
                };
                let hit = stall_hits_srv.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let _ = read_http_request_head(&mut sock).await;
                    if hit == 0 {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        return;
                    }
                    let _ = sock
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                    let _ = sock.flush().await;
                });
            }
        });

        let v4_url = format!("http://127.0.0.1:{stall_port}/seg?ip=127.0.0.1");
        let started = Instant::now();
        let resp = send_upstream_get_with_timeout(
            &proxy,
            &v4_url,
            "test-ua",
            None,
            Duration::from_millis(150),
        )
        .await
        .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.text().await.unwrap(), "ok");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(proxy.pinned_v4_failures.load(Ordering::Relaxed), 1);
        assert_eq!(stall_hits.load(Ordering::SeqCst), 2);
        stall_task.abort();

        let ok_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ok_port = ok_listener.local_addr().unwrap().port();
        let ok_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = ok_listener.accept().await else {
                    break;
                };
                let _ = read_http_request_head(&mut sock).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
                let _ = sock.flush().await;
            }
        });

        let v6_url = format!("http://127.0.0.1:{ok_port}/seg?ip=2001:db8::1");
        let (_, v6_pinned) = proxy.http_clients().client_for_url(&v6_url);
        if v6_pinned {
            for expected_failures in [1u32, 2, 2] {
                let r = send_upstream_get_with_timeout(
                    &proxy,
                    &v6_url,
                    "test-ua",
                    None,
                    Duration::from_millis(200),
                )
                .await
                .unwrap();
                assert_eq!(r.status(), StatusCode::OK);
                assert_eq!(
                    proxy.pinned_v6_failures.load(Ordering::Relaxed),
                    expected_failures
                );
            }
            assert!(proxy.is_pinned_family_bypassed(Some(IpFamily::V6)));

            proxy.clear_remote_entries();
            assert_eq!(proxy.pinned_v6_failures.load(Ordering::Relaxed), 0);
            assert!(!proxy.is_pinned_family_bypassed(Some(IpFamily::V6)));

            for _ in 0..PINNED_FAILOVER_THRESHOLD {
                let _ = send_upstream_get_with_timeout(
                    &proxy,
                    &v6_url,
                    "test-ua",
                    None,
                    Duration::from_millis(200),
                )
                .await
                .unwrap();
            }
            assert!(proxy.is_pinned_family_bypassed(Some(IpFamily::V6)));
            proxy.update_http_clients(clients);
            assert_eq!(proxy.pinned_v6_failures.load(Ordering::Relaxed), 0);
        }
        ok_task.abort();
    }

    #[tokio::test]
    async fn serve_playlist_audio_only_propagates_upstream_errors() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream.accept().await else {
                    break;
                };
                let (path, _) = read_http_request_head(&mut sock).await;
                let (status, content_type, body) = match path.as_str() {
                    "/master_403.m3u8" => (
                        "200 OK",
                        "application/vnd.apple.mpegurl",
                        "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio_403.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=3000000,CODECS=\"avc1.640028\",RESOLUTION=1920x1080,AUDIO=\"aud\"\nv1080.m3u8\n",
                    ),
                    "/audio_403.m3u8" => ("403 Forbidden", "text/plain", ""),
                    "/master_410.m3u8" => (
                        "200 OK",
                        "application/vnd.apple.mpegurl",
                        "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio_410.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=3000000,CODECS=\"avc1.640028\",RESOLUTION=1920x1080,AUDIO=\"aud\"\nv1080.m3u8\n",
                    ),
                    "/audio_410.m3u8" => ("410 Gone", "text/plain", ""),
                    "/master_html.m3u8" => (
                        "200 OK",
                        "application/vnd.apple.mpegurl",
                        "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio_html.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=3000000,CODECS=\"avc1.640028\",RESOLUTION=1920x1080,AUDIO=\"aud\"\nv1080.m3u8\n",
                    ),
                    "/audio_html.m3u8" => ("200 OK", "text/html", "<html>bad</html>"),
                    _ => ("404 Not Found", "text/plain", ""),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            }
        });

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let http = reqwest::Client::new();

        for (path, expected) in [
            ("/master_403.m3u8", StatusCode::FORBIDDEN),
            ("/master_410.m3u8", StatusCode::GONE),
            ("/master_html.m3u8", StatusCode::BAD_GATEWAY),
        ] {
            let local = proxy.register_hls_with_options(
                &format!("http://127.0.0.1:{upstream_port}{path}"),
                1080,
                Some("en"),
                "vp9",
                true,
                yt_core::StreamSource::VisionOs.user_agent(),
            );
            let resp = http.get(&local).send().await.unwrap();
            assert_eq!(resp.status(), expected, "unexpected status for {path}");
        }
        server_task.abort();
    }

    #[tokio::test]
    async fn serve_stream_does_not_prefetch_on_http_200_full_body() {
        use std::sync::atomic::AtomicUsize;

        let total = FIRST_CHUNK + 64 * 1024;
        let payload = Arc::new(vec![0x5Au8; total as usize]);
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let payload_srv = Arc::clone(&payload);

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream.accept().await else {
                    break;
                };
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let _ = read_http_request_head(&mut sock).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload_srv.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&payload_srv).await;
                let _ = sock.flush().await;
            }
        });

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let target_url = format!("http://127.0.0.1:{upstream_port}/videoplayback");
        let id = proxy.insert_entry(StreamEntry::Stream {
            ua: stream_user_agent(&target_url),
            url: target_url,
            len: None,
            mime: "video/mp4".to_string(),
        });
        let local_url = format!("{}/s/{id}", proxy.base_url());

        let resp = reqwest::Client::new().get(&local_url).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.bytes().await.unwrap();
        assert_eq!(body.len(), payload.len());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server_task.abort();
    }

    #[tokio::test]
    async fn serve_caption_normalizes_json3_falls_back_and_scopes_cookies() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let path = req_text
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let (status, content_type, body) = match path.as_str() {
                    "/timedtext_json3" => (
                        "200 OK",
                        "application/json",
                        r#"{"events":[{"tStartMs":1000,"dDurationMs":2000,"segs":[{"utf8":"Hello "},{"utf8":"world"}]},{"tStartMs":3500,"dDurationMs":1500,"segs":[{"utf8":"Second cue"}]}]}"#.to_string(),
                    ),
                    "/timedtext_raw" => (
                        "200 OK",
                        "text/vtt",
                        "WEBVTT\n\nNOTE empty caption track\n".to_string(),
                    ),
                    "/cookie_echo" => {
                        let cookie_val = req_text
                            .lines()
                            .find(|l| l.to_ascii_lowercase().starts_with("cookie:"))
                            .and_then(|l| l.split_once(':'))
                            .map(|(_, v)| v.trim().to_string())
                            .unwrap_or_default();
                        ("200 OK", "text/plain", cookie_val)
                    }
                    _ => ("404 Not Found", "text/plain", String::new()),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            }
        });

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        proxy.set_caption_cookie(Some("  SID=abc; SAPISID=xyz  ".to_string()));

        assert_eq!(
            caption_cookie_for_url(&proxy, "https://www.youtube.com/api/timedtext?v=abc").as_deref(),
            Some("SID=abc; SAPISID=xyz")
        );
        assert_eq!(
            caption_cookie_for_url(&proxy, "https://youtube.com/api/timedtext?v=abc").as_deref(),
            Some("SID=abc; SAPISID=xyz")
        );
        assert!(caption_cookie_for_url(&proxy, "https://evil-youtube.com/api/timedtext").is_none());
        assert!(caption_cookie_for_url(&proxy, "https://example.com/cap.vtt").is_none());

        let (_, echoed) = fetch_bytes_with_retries_and_cookie(
            &proxy,
            &format!("http://127.0.0.1:{upstream_port}/cookie_echo"),
            "TestUA",
            Some("SID=abc; SAPISID=xyz"),
        )
        .await
        .unwrap();
        assert_eq!(echoed.as_ref(), b"SID=abc; SAPISID=xyz");

        proxy.set_caption_cookie(None);
        assert!(
            caption_cookie_for_url(&proxy, "https://www.youtube.com/api/timedtext?v=abc").is_none()
        );

        let http = reqwest::Client::new();
        let json3_local = proxy.register_caption(&format!(
            "http://127.0.0.1:{upstream_port}/timedtext_json3"
        ));
        let resp = http.get(&json3_local).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let vtt = resp.text().await.unwrap();
        assert!(vtt.starts_with("WEBVTT"));
        assert!(vtt.contains("00:00:01.000 --> 00:00:03.000"));
        assert!(vtt.contains("Hello world"));
        assert!(vtt.contains("Second cue"));

        let raw_local = proxy.register_caption(&format!(
            "http://127.0.0.1:{upstream_port}/timedtext_raw"
        ));
        let resp_raw = http.get(&raw_local).send().await.unwrap();
        assert_eq!(resp_raw.status(), StatusCode::OK);
        let raw_body = resp_raw.text().await.unwrap();
        assert_eq!(raw_body, "WEBVTT\n\nNOTE empty caption track\n");

        server_task.abort();
    }

    #[tokio::test]
    async fn serve_caption_falls_back_from_empty_vtt_to_json3_and_srv3() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let path = req_text
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let (status, content_type, body) = if path.starts_with("/tt_json3?") {
                    if path.contains("sig=keep1") && path.contains("fmt=vtt") {
                        ("200 OK", "text/vtt", String::new())
                    } else if path.contains("sig=keep1") && path.contains("fmt=json3") {
                        (
                            "200 OK",
                            "application/json",
                            r#"{"events":[{"tStartMs":2000,"dDurationMs":1500,"segs":[{"utf8":"Fallback json3"}]}]}"#.to_string(),
                        )
                    } else {
                        ("404 Not Found", "text/plain", String::new())
                    }
                } else if path.starts_with("/tt_srv3?") {
                    if path.contains("sig=keep2") && (path.contains("fmt=vtt") || path.contains("fmt=json3")) {
                        ("200 OK", "text/plain", "   \n".to_string())
                    } else if path.contains("sig=keep2") && path.contains("fmt=srv3") {
                        (
                            "200 OK",
                            "application/xml",
                            r#"<timedtext><body><p t="500" d="1000">Fallback srv3</p></body></timedtext>"#.to_string(),
                        )
                    } else {
                        ("404 Not Found", "text/plain", String::new())
                    }
                } else {
                    ("404 Not Found", "text/plain", String::new())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            }
        });

        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let http = reqwest::Client::new();

        let json3_fb = proxy.register_caption(&format!(
            "http://127.0.0.1:{upstream_port}/tt_json3?v=abc&sig=keep1&fmt=vtt"
        ));
        let resp = http.get(&json3_fb).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let vtt = resp.text().await.unwrap();
        assert!(vtt.starts_with("WEBVTT"), "{vtt}");
        assert!(vtt.contains("00:00:02.000 --> 00:00:03.500"), "{vtt}");
        assert!(vtt.contains("Fallback json3"), "{vtt}");

        let srv3_fb = proxy.register_caption(&format!(
            "http://127.0.0.1:{upstream_port}/tt_srv3?v=xyz&sig=keep2&fmt=vtt"
        ));
        let resp2 = http.get(&srv3_fb).send().await.unwrap();
        assert_eq!(resp2.status(), StatusCode::OK);
        let vtt2 = resp2.text().await.unwrap();
        assert!(vtt2.starts_with("WEBVTT"), "{vtt2}");
        assert!(vtt2.contains("00:00:00.500 --> 00:00:01.500"), "{vtt2}");
        assert!(vtt2.contains("Fallback srv3"), "{vtt2}");

        server_task.abort();
    }

    #[tokio::test]
    async fn media_responses_send_cache_control_no_store_while_assets_stay_cacheable() {
        use reqwest::header::CACHE_CONTROL;

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let payload = b"0123456789abcdefghijklmnopqrstuvwxyz";

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = upstream.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let head = String::from_utf8_lossy(&buf[..n]);
                let range_hdr = head.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim().eq_ignore_ascii_case("range").then(|| v.trim())
                });
                if let Some((start, end)) = range_hdr
                    .and_then(|v| v.strip_prefix("bytes="))
                    .and_then(|v| v.split_once('-'))
                    .and_then(|(s, e)| Some((s.parse::<usize>().ok()?, e.parse::<usize>().ok()?)))
                {
                    let end = end.min(payload.len() - 1);
                    let slice = &payload[start..=end];
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len(),
                        slice.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.write_all(slice).await;
                } else {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.write_all(payload).await;
                }
                let _ = sock.flush().await;
            }
        });

        let proxy = StreamProxy::start_with_assets(
            StreamHttpClients::single(reqwest::Client::new()),
            b"/* js */",
            b"/* css */",
        )
        .await
        .unwrap();
        let http = reqwest::Client::new();

        let pass_url = proxy.register_pass(&format!("http://127.0.0.1:{upstream_port}/seg.ts"));
        let pass_resp = http.get(&pass_url).send().await.unwrap();
        assert_eq!(pass_resp.status(), StatusCode::OK);
        assert_eq!(
            pass_resp
                .headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert_eq!(pass_resp.bytes().await.unwrap().as_ref(), payload);

        let stream_target = format!("http://127.0.0.1:{upstream_port}/videoplayback");
        let stream_id = proxy.insert_entry(StreamEntry::Stream {
            ua: stream_user_agent(&stream_target),
            url: stream_target,
            len: Some(payload.len() as u64),
            mime: "video/mp4".to_string(),
        });
        let stream_url = format!("{}/s/{stream_id}", proxy.base_url());

        let full_resp = http.get(&stream_url).send().await.unwrap();
        assert_eq!(full_resp.status(), StatusCode::OK);
        assert_eq!(
            full_resp
                .headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert_eq!(full_resp.bytes().await.unwrap().as_ref(), payload);

        let partial_resp = http
            .get(&stream_url)
            .header(RANGE, "bytes=0-9")
            .send()
            .await
            .unwrap();
        assert_eq!(partial_resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            partial_resp
                .headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert_eq!(partial_resp.bytes().await.unwrap().as_ref(), &payload[..10]);

        let css_resp = http.get(proxy.style_css_url()).send().await.unwrap();
        assert_eq!(
            css_resp
                .headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("public, max-age=86400")
        );
        let js_resp = http.get(proxy.hls_js_url()).send().await.unwrap();
        assert_eq!(
            js_resp
                .headers()
                .get(CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("public, max-age=86400")
        );

        server_task.abort();
    }

    #[tokio::test]
    async fn rewrite_master_pin_single_and_hevc_and_h264_and_audio_group_rules() {
        let proxy = StreamProxy::start(reqwest::Client::new(), b"")
            .await
            .unwrap();
        let base = Url::parse("https://manifest.googlevideo.com/master.m3u8").unwrap();
        let master = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a_high\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio/en.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a_low\",NAME=\"Spanish\",LANGUAGE=\"es\",DEFAULT=NO,URI=\"audio/es.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=18000000,CODECS=\"hvc1.1.6.L153.B0,mp4a.40.2\",RESOLUTION=3840x2160,AUDIO=\"a_high\"
v2160_hevc.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=12000000,CODECS=\"vp09.00.50.08,mp4a.40.2\",RESOLUTION=3840x2160,AUDIO=\"a_high\"
v2160_vp9.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=6000000,CODECS=\"vp09.00.41.08,mp4a.40.2\",RESOLUTION=1920x1080,AUDIO=\"a_high\"
v1080_vp9.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=4500000,CODECS=\"avc1.640028,mp4a.40.2\",RESOLUTION=1920x1080,AUDIO=\"a_high\"
v1080_h264.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=500000,CODECS=\"avc1.4d401e,mp4a.40.2\",RESOLUTION=640x360,AUDIO=\"a_low\"
v360_es.m3u8
";

        let pinned = proxy.rewrite_master_with_options(
            master,
            2160,
            None,
            "vp9",
            false,
            Some(&base),
            stream_user_agent(base.as_str()),
            HlsRewriteOptions {
                pin_single: true,
                allow_hevc: true,
                strict_codec: false,
            },
        );
        let pinned_rungs: Vec<&str> = pinned
            .lines()
            .filter(|l| l.starts_with("#EXT-X-STREAM-INF"))
            .collect();
        assert_eq!(pinned_rungs.len(), 1, "got: {pinned_rungs:?}");
        assert!(pinned_rungs[0].contains("3840x2160"));
        assert!(pinned_rungs[0].contains("vp09.00.50.08"));

        let hevc_only = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=18000000,CODECS=\"hvc1.1.6.L153.B0\",RESOLUTION=3840x2160
v2160_hevc.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3500000,CODECS=\"avc1.640028\",RESOLUTION=1920x1080
v1080_h264.m3u8
";
        let with_hevc = proxy.rewrite_master_with_options(
            hevc_only,
            2160,
            None,
            "vp9",
            false,
            Some(&base),
            stream_user_agent(base.as_str()),
            HlsRewriteOptions {
                pin_single: true,
                allow_hevc: true,
                strict_codec: false,
            },
        );
        assert!(with_hevc.contains("3840x2160"), "{with_hevc}");
        let without_hevc = proxy.rewrite_master_with_options(
            hevc_only,
            2160,
            None,
            "vp9",
            false,
            Some(&base),
            stream_user_agent(base.as_str()),
            HlsRewriteOptions {
                pin_single: true,
                allow_hevc: false,
                strict_codec: false,
            },
        );
        assert!(without_hevc.contains("1920x1080"), "{without_hevc}");

        let explicit_4k_h264_pref = proxy.rewrite_master_with_options(
            master,
            2160,
            None,
            "h264",
            false,
            Some(&base),
            stream_user_agent(base.as_str()),
            HlsRewriteOptions {
                pin_single: true,
                allow_hevc: false,
                strict_codec: false,
            },
        );
        assert!(explicit_4k_h264_pref.contains("3840x2160"), "{explicit_4k_h264_pref}");

        let strict_h264_fb = proxy.rewrite_master_with_options(
            master,
            2160,
            None,
            "h264",
            false,
            Some(&base),
            stream_user_agent(base.as_str()),
            HlsRewriteOptions {
                pin_single: true,
                allow_hevc: false,
                strict_codec: true,
            },
        );
        assert!(strict_h264_fb.contains("1920x1080"), "{strict_h264_fb}");
        assert!(strict_h264_fb.contains("avc1.640028"), "{strict_h264_fb}");

        let audio_low_only = proxy.rewrite_master_with_options(
            master,
            2160,
            Some("Spanish"),
            "vp9",
            false,
            Some(&base),
            stream_user_agent(base.as_str()),
            HlsRewriteOptions {
                pin_single: true,
                allow_hevc: false,
                strict_codec: false,
            },
        );
        assert!(audio_low_only.contains("3840x2160"), "{audio_low_only}");
    }
}
