pub mod auth;
pub mod config;
pub mod error;
pub mod innertube;
pub mod json;
pub mod potoken;
pub mod streams;
pub mod studio;
pub mod transcript;
pub mod types;

#[cfg(feature = "browser-login")]
pub use auth::detected_browser_name;
pub use auth::{AuthSession, TvOAuthTokens, WatchtimeSession, WebCookieSession};
pub use config::{
    BROWSER_UA, ClientConfig, IpFamily, REGION_ALL, StreamHttpClients, WORLD_REGIONS,
    build_api_http_clients, build_http_client, build_stream_http_clients, effective_gl,
    extract_url_ip_family,
};
pub use error::{Result, YtError};
pub use innertube::{backfill_items_channel_meta, explore_categories};
pub use potoken::{ColdStartPoTokenProvider, PoToken, PoTokenProvider, create_cold_start_token};
pub use streams::{
    ANDROID_UA, ANDROID_VR_UA, FormatPreferences, IOS_PRODUCER_UA, MWEB_UA, WEB_SAFARI_UA,
    fmt_class, hls_audio_choice, hls_media_name, is_hdr_codecs, normalize_codec_pref,
    parse_hls_master, pick_formats, quality_class, stream_user_agent,
};
pub use studio::{
    StudioBackend, StudioChunkResult, StudioOAuthConfig, StudioOAuthPending, StudioOAuthTokens,
    StudioPrivacy, StudioUploadInit, StudioVideoCategory, StudioVideoItem, StudioVideoListPage,
    StudioVideoMetadataUpdate,
};
pub use transcript::{build_timedtext_url, parse_transcript};
pub use types::*;

use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const PAGE_CACHE_MAX_ENTRIES: usize = 32;
const PAGE_CACHE_TTL: Duration = Duration::from_secs(120);

pub(crate) struct CachedStreamEntry {
    pub(crate) info: StreamInfo,
    pub(crate) inserted_at: Instant,
    pub(crate) ttl: Duration,
    pub(crate) earliest_expire: Option<u64>,
}

#[derive(Clone)]
pub(crate) enum PageCacheValue {
    HomeFeed(HomeFeedPage),
    Page(Page),
    Channel(ChannelPage),
    Playlist(PlaylistPage),
}

pub(crate) struct YtClientInner {
    pub(crate) api_clients: RwLock<config::StreamHttpClients>,
    pub(crate) prefer_ipv4_api: AtomicBool,
    pub(crate) stream_clients: RwLock<config::StreamHttpClients>,
    pub(crate) system_proxy: RwLock<Option<String>>,
    pub(crate) network_epoch: AtomicU64,
    pub(crate) config: RwLock<ClientConfig>,
    pub(crate) visitor_cache: Mutex<Option<(String, Instant, u64)>>,
    pub(crate) ios_visitor: Mutex<String>,
    pub(crate) stream_cache: Mutex<HashMap<String, CachedStreamEntry>>,
    pub(crate) page_cache: RwLock<HashMap<String, (Instant, PageCacheValue)>>,
    pub(crate) inflight_streams: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub(crate) po_provider: Arc<dyn PoTokenProvider>,
    pub(crate) auth: RwLock<auth::AuthSession>,
    pub(crate) sts_cache: Mutex<Option<(u64, Instant, u64, u64)>>,
    pub(crate) history_removal_tokens: Mutex<HashMap<String, String>>,
    pub(crate) tv_refresh_lock: tokio::sync::Mutex<()>,
    pub(crate) auth_dirty: AtomicBool,
    pub(crate) session_expired_notice: AtomicBool,
    pub(crate) auth_generation: AtomicU64,
    pub(crate) studio_oauth: RwLock<Option<studio::StudioOAuthTokens>>,
    pub(crate) studio_refresh_lock: tokio::sync::Mutex<()>,
    pub(crate) studio_oauth_dirty: AtomicBool,
    pub(crate) studio_bootstrap: RwLock<Option<(Instant, studio::StudioWebBootstrap)>>,
}

#[derive(Clone)]
pub struct YtClient {
    pub(crate) inner: Arc<YtClientInner>,
}

impl YtClient {
    pub fn new(config: ClientConfig) -> Result<Self> {
        Self::new_with_system_proxy(config, None)
    }

    pub fn new_with_system_proxy(
        config: ClientConfig,
        system_proxy: Option<String>,
    ) -> Result<Self> {
        let normalized = system_proxy
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let api_clients = build_api_http_clients(&config, normalized.as_deref())?;
        let stream_clients = build_stream_http_clients(&config, normalized.as_deref())?;
        Ok(Self::from_parts(
            config,
            api_clients,
            stream_clients,
            normalized,
            Arc::new(ColdStartPoTokenProvider),
        ))
    }

    fn from_parts(
        config: ClientConfig,
        api_clients: StreamHttpClients,
        stream_clients: StreamHttpClients,
        system_proxy: Option<String>,
        po_provider: Arc<dyn PoTokenProvider>,
    ) -> Self {
        Self {
            inner: Arc::new(YtClientInner {
                api_clients: RwLock::new(api_clients),
                prefer_ipv4_api: AtomicBool::new(false),
                stream_clients: RwLock::new(stream_clients),
                system_proxy: RwLock::new(system_proxy),
                network_epoch: AtomicU64::new(1),
                config: RwLock::new(config),
                visitor_cache: Mutex::new(None),
                ios_visitor: Mutex::new(String::new()),
                stream_cache: Mutex::new(HashMap::new()),
                page_cache: RwLock::new(HashMap::new()),
                inflight_streams: Mutex::new(HashMap::new()),
                po_provider,
                auth: RwLock::new(auth::AuthSession::default()),
                sts_cache: Mutex::new(None),
                history_removal_tokens: Mutex::new(HashMap::new()),
                tv_refresh_lock: tokio::sync::Mutex::new(()),
                auth_dirty: AtomicBool::new(false),
                session_expired_notice: AtomicBool::new(false),
                auth_generation: AtomicU64::new(1),
                studio_oauth: RwLock::new(None),
                studio_refresh_lock: tokio::sync::Mutex::new(()),
                studio_oauth_dirty: AtomicBool::new(false),
                studio_bootstrap: RwLock::new(None),
            }),
        }
    }

    pub fn with_po_provider(
        config: ClientConfig,
        po_provider: Arc<dyn PoTokenProvider>,
    ) -> Result<Self> {
        let api_clients = build_api_http_clients(&config, None)?;
        let stream_clients = build_stream_http_clients(&config, None)?;
        Ok(Self::from_parts(
            config,
            api_clients,
            stream_clients,
            None,
            po_provider,
        ))
    }

    pub fn auth_generation(&self) -> u64 {
        self.inner.auth_generation.load(Ordering::SeqCst)
    }

    pub(crate) fn bump_auth_generation(&self) -> u64 {
        self.inner.auth_generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn detached_client(&self) -> Self {
        let config = self.config();
        let system_proxy = self.inner.system_proxy.read().clone();
        let api_clients = build_api_http_clients(&config, system_proxy.as_deref())
            .unwrap_or_else(|_| self.inner.api_clients.read().clone());
        let stream_clients = build_stream_http_clients(&config, system_proxy.as_deref())
            .unwrap_or_else(|_| self.stream_http_clients());
        Self::from_parts(
            config,
            api_clients,
            stream_clients,
            system_proxy,
            Arc::clone(&self.inner.po_provider),
        )
    }

    pub fn clear_page_cache(&self) {
        self.inner.page_cache.write().clear();
    }

    pub(crate) fn page_cache_get(&self, key: &str) -> Option<PageCacheValue> {
        let cache = self.inner.page_cache.read();
        let (ts, val) = cache.get(key)?;
        (ts.elapsed() < PAGE_CACHE_TTL).then(|| val.clone())
    }

    pub(crate) fn page_cache_put(&self, key: String, val: PageCacheValue) {
        let mut cache = self.inner.page_cache.write();
        cache.retain(|_, (ts, _)| ts.elapsed() < PAGE_CACHE_TTL);
        if cache.len() >= PAGE_CACHE_MAX_ENTRIES
            && !cache.contains_key(&key)
            && let Some(oldest_key) = cache
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest_key);
        }
        cache.insert(key, (Instant::now(), val));
    }

    pub(crate) fn maybe_capture_visitor(&self, response: &serde_json::Value) {
        if let Some(v) = response
            .pointer("/responseContext/visitorData")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut slot = self.inner.ios_visitor.lock();
            if slot.is_empty() {
                *slot = v.to_string();
            }
        }
    }

    pub fn swap_account_session(
        &self,
        session: Option<auth::AuthSession>,
        studio_oauth: Option<studio::StudioOAuthTokens>,
    ) {
        self.bump_auth_generation();
        *self.inner.auth.write() = session.unwrap_or_default();
        *self.inner.studio_oauth.write() = studio_oauth;
        self.clear_stream_cache();
        self.clear_page_cache();
        self.clear_visitor_cache();
        self.inner.ios_visitor.lock().clear();
        self.inner.history_removal_tokens.lock().clear();
        *self.inner.studio_bootstrap.write() = None;
        self.inner.auth_dirty.store(false, Ordering::SeqCst);
        self.inner
            .session_expired_notice
            .store(false, Ordering::SeqCst);
        self.inner.studio_oauth_dirty.store(false, Ordering::SeqCst);
    }

    pub fn take_auth_dirty(&self) -> bool {
        self.inner.auth_dirty.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn set_auth_dirty(&self, dirty: bool) {
        self.inner.auth_dirty.store(dirty, Ordering::Release);
    }

    pub fn take_session_expired_notice(&self) -> bool {
        self.inner
            .session_expired_notice
            .swap(false, Ordering::AcqRel)
    }

    pub(crate) fn set_session_expired_notice(&self, expired: bool) {
        self.inner
            .session_expired_notice
            .store(expired, Ordering::Release);
    }

    pub fn take_studio_oauth_dirty(&self) -> bool {
        self.inner.studio_oauth_dirty.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn set_studio_oauth_dirty(&self, dirty: bool) {
        self.inner
            .studio_oauth_dirty
            .store(dirty, Ordering::Release);
    }

    pub(crate) fn api_client(&self) -> reqwest::Client {
        let use_ipv4 = self.inner.prefer_ipv4_api.load(Ordering::Acquire)
            && !self.inner.config.read().ipv4_only;
        let clients = self.inner.api_clients.read();
        if use_ipv4 && let Some(v4) = clients.ipv4_client() {
            return v4;
        }
        clients.default_client()
    }

    pub(crate) fn prefer_ipv4_api(&self) -> bool {
        self.inner.prefer_ipv4_api.load(Ordering::Acquire)
    }

    pub(crate) fn set_prefer_ipv4_api(&self, prefer: bool) {
        self.inner.prefer_ipv4_api.store(prefer, Ordering::Release);
    }

    pub(crate) fn has_ipv4_api_client(&self) -> bool {
        !self.inner.config.read().ipv4_only
            && self.inner.api_clients.read().ipv4_client().is_some()
    }

    pub fn http_client(&self) -> reqwest::Client {
        self.api_client()
    }

    pub fn stream_http_clients(&self) -> StreamHttpClients {
        self.inner.stream_clients.read().clone()
    }

    pub(crate) fn network_epoch(&self) -> u64 {
        self.inner.network_epoch.load(Ordering::SeqCst)
    }

    pub(crate) fn bump_network_epoch(&self) {
        self.inner.network_epoch.fetch_add(1, Ordering::SeqCst);
    }

    fn rebuild_clients(&self, cfg: &ClientConfig, sys_proxy: Option<&str>) -> Result<()> {
        let api_clients = build_api_http_clients(cfg, sys_proxy)?;
        let stream_clients = build_stream_http_clients(cfg, sys_proxy)?;
        *self.inner.api_clients.write() = api_clients;
        *self.inner.stream_clients.write() = stream_clients;
        Ok(())
    }

    pub fn set_system_proxy(&self, proxy: Option<String>) -> Result<bool> {
        let normalized = proxy
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if *self.inner.system_proxy.read() == normalized {
            return Ok(false);
        }
        let cfg = self.config();
        self.rebuild_clients(&cfg, normalized.as_deref())?;
        *self.inner.system_proxy.write() = normalized;
        self.set_prefer_ipv4_api(false);
        self.bump_network_epoch();
        self.clear_stream_cache();
        self.clear_page_cache();
        self.clear_visitor_cache();
        self.inner.ios_visitor.lock().clear();
        Ok(true)
    }

    pub fn reset_network_state(&self) -> Result<()> {
        let cfg = self.config();
        let sys_proxy = self.inner.system_proxy.read().clone();
        self.rebuild_clients(&cfg, sys_proxy.as_deref())?;
        self.set_prefer_ipv4_api(false);
        self.bump_network_epoch();
        self.clear_stream_cache();
        self.clear_page_cache();
        self.clear_visitor_cache();
        self.inner.ios_visitor.lock().clear();
        Ok(())
    }

    pub fn config(&self) -> ClientConfig {
        self.inner.config.read().clone()
    }

    pub fn update_config(&self, new_config: ClientConfig) -> Result<()> {
        let (rebuild_http, network_changed) = {
            let cur = self.inner.config.read();
            let network_changed =
                cur.ipv4_only != new_config.ipv4_only || cur.proxy_url != new_config.proxy_url;
            let rebuild_http = network_changed || cur.timeout_secs != new_config.timeout_secs;
            (rebuild_http, network_changed)
        };
        if rebuild_http {
            let sys_proxy = self.inner.system_proxy.read().clone();
            self.rebuild_clients(&new_config, sys_proxy.as_deref())?;
        }
        if network_changed {
            self.set_prefer_ipv4_api(false);
            self.bump_network_epoch();
            self.clear_stream_cache();
            self.clear_visitor_cache();
            self.inner.ios_visitor.lock().clear();
        }
        self.clear_page_cache();
        *self.inner.config.write() = new_config;
        Ok(())
    }

    pub fn po_provider(&self) -> &Arc<dyn PoTokenProvider> {
        &self.inner.po_provider
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn detached_client_is_isolated_from_active_session() {
        let cfg = ClientConfig {
            language: "vi".into(),
            region: "VN".into(),
            ipv4_only: true,
            proxy_url: Some("http://127.0.0.1:9".into()),
            timeout_secs: 15,
        };
        let active = YtClient::new(cfg.clone()).unwrap();
        active.load_auth_session(AuthSession {
            tv: Some(TvOAuthTokens {
                access_token: "tv_a".into(),
                refresh_token: "tv_ref_a".into(),
                expires_at: 9_999_999_999,
            }),
            web: Some(WebCookieSession {
                cookies: BTreeMap::from([
                    ("SAPISID".into(), "sap_a".into()),
                    ("SID".into(), "sid_a".into()),
                ]),
                ..Default::default()
            }),
            account: Some(AccountInfo {
                name: "Account A".into(),
                ..Default::default()
            }),
            ..Default::default()
        });
        active.load_studio_oauth(Some(StudioOAuthTokens {
            client_id: "cid_a".into(),
            access_token: "st_a".into(),
            refresh_token: "st_ref_a".into(),
            expires_at: 9_999_999_999,
            ..Default::default()
        }));

        let detached = active.detached_client();
        assert_eq!(detached.config(), cfg);
        assert_eq!(detached.auth_generation(), 1);
        assert!(!detached.is_signed_in());
        assert!(detached.studio_oauth().is_none());
        assert_eq!(detached.auth_session(), AuthSession::default());

        detached.load_auth_session(AuthSession {
            tv: Some(TvOAuthTokens {
                access_token: "tv_b".into(),
                refresh_token: "tv_ref_b".into(),
                expires_at: 9_999_999_999,
            }),
            ..Default::default()
        });
        detached.load_studio_oauth(Some(StudioOAuthTokens {
            client_id: "cid_b".into(),
            access_token: "st_b".into(),
            refresh_token: "st_ref_b".into(),
            expires_at: 9_999_999_999,
            ..Default::default()
        }));
        detached.set_auth_dirty(true);
        detached.set_studio_oauth_dirty(true);

        assert_eq!(
            active.auth_session().tv.as_ref().map(|t| t.access_token.as_str()),
            Some("tv_a")
        );
        assert_eq!(
            active.studio_oauth().as_ref().map(|t| t.access_token.as_str()),
            Some("st_a")
        );
        assert!(!active.take_auth_dirty());
        assert!(!active.take_studio_oauth_dirty());
    }

    #[test]
    fn swap_account_session_clears_caches_resets_dirty_and_bumps_generation() {
        let client = YtClient::new(ClientConfig {
            proxy_url: Some("http://127.0.0.1:9".into()),
            ..Default::default()
        })
        .unwrap();
        let initial_gen = client.auth_generation();
        assert_eq!(initial_gen, 1);

        client.inner.stream_cache.lock().insert(
            "dQw4w9WgXcQ".into(),
            CachedStreamEntry {
                info: StreamInfo::default(),
                inserted_at: Instant::now(),
                ttl: Duration::from_secs(4 * 3600),
                earliest_expire: None,
            },
        );
        *client.inner.visitor_cache.lock() = Some(("vis_old".into(), Instant::now(), 1));
        *client.inner.ios_visitor.lock() = "ios_vis_old".into();
        client
            .inner
            .history_removal_tokens
            .lock()
            .insert("dQw4w9WgXcQ".into(), "rem_tok".into());
        *client.inner.studio_bootstrap.write() = Some((
            Instant::now(),
            studio::StudioWebBootstrap {
                channel_id: "UCold".into(),
                ..Default::default()
            },
        ));
        client.set_auth_dirty(true);
        client.set_studio_oauth_dirty(true);

        let next_auth = AuthSession {
            tv: Some(TvOAuthTokens {
                access_token: "next_tv".into(),
                refresh_token: "next_tv_ref".into(),
                expires_at: 9_999_999_999,
            }),
            account: Some(AccountInfo {
                name: "Account B".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let next_studio = StudioOAuthTokens {
            client_id: "cid_b".into(),
            access_token: "next_studio".into(),
            refresh_token: "next_studio_ref".into(),
            expires_at: 9_999_999_999,
            ..Default::default()
        };

        client.swap_account_session(Some(next_auth.clone()), Some(next_studio.clone()));

        assert_eq!(client.auth_generation(), initial_gen + 1);
        assert_eq!(client.auth_session(), next_auth);
        assert_eq!(client.studio_oauth(), Some(next_studio));
        assert!(client.inner.stream_cache.lock().is_empty());
        assert!(client.inner.visitor_cache.lock().is_none());
        assert!(client.inner.ios_visitor.lock().is_empty());
        assert!(client.inner.history_removal_tokens.lock().is_empty());
        assert!(client.inner.studio_bootstrap.read().is_none());
        assert!(!client.take_auth_dirty());
        assert!(!client.take_studio_oauth_dirty());

        client.set_session_expired_notice(true);
        assert!(client.take_session_expired_notice());
        assert!(!client.take_session_expired_notice());

        client.set_auth_dirty(true);
        client.set_session_expired_notice(true);
        client.set_studio_oauth_dirty(true);
        client.swap_account_session(None, None);

        assert_eq!(client.auth_generation(), initial_gen + 2);
        assert_eq!(client.auth_session(), AuthSession::default());
        assert!(client.studio_oauth().is_none());
        assert!(!client.take_auth_dirty());
        assert!(!client.take_session_expired_notice());
        assert!(!client.take_studio_oauth_dirty());
    }

    #[test]
    fn page_cache_invalidates_on_clear_account_config_and_reset() {
        let client = YtClient::new_with_system_proxy(
            ClientConfig::default(),
            Some("http://127.0.0.1:9".into()),
        )
        .unwrap();
        assert!(!client
            .set_system_proxy(Some("http://127.0.0.1:9".into()))
            .unwrap());

        client.page_cache_put("k1".into(), PageCacheValue::Page(Page::default()));
        assert!(client.page_cache_get("k1").is_some());
        client.clear_page_cache();
        assert!(client.page_cache_get("k1").is_none());

        client.page_cache_put("k2".into(), PageCacheValue::Page(Page::default()));
        client.swap_account_session(None, None);
        assert!(client.page_cache_get("k2").is_none());

        client.page_cache_put("k3".into(), PageCacheValue::Page(Page::default()));
        client
            .update_config(ClientConfig {
                language: "vi".into(),
                ..Default::default()
            })
            .unwrap();
        assert!(client.page_cache_get("k3").is_none());

        client.page_cache_put("k4".into(), PageCacheValue::Page(Page::default()));
        client.set_prefer_ipv4_api(true);
        assert!(client.prefer_ipv4_api());
        client.reset_network_state().unwrap();
        assert!(client.page_cache_get("k4").is_none());
        assert!(!client.prefer_ipv4_api());
    }
}
