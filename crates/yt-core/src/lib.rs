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
pub use config::{BROWSER_UA, ClientConfig, REGION_ALL, WORLD_REGIONS, build_http_client, effective_gl};
pub use error::{Result, YtError};
pub use innertube::{backfill_items_channel_meta, explore_categories};
pub use potoken::{ColdStartPoTokenProvider, PoToken, PoTokenProvider, create_cold_start_token};
pub use streams::{
    ANDROID_VR_UA, FormatPreferences, fmt_class, hls_audio_choice, hls_media_name, is_hdr_codecs,
    normalize_codec_pref, parse_hls_master, pick_formats, quality_class, stream_user_agent,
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
use std::time::Instant;

pub(crate) struct YtClientInner {
    pub(crate) http: RwLock<reqwest::Client>,
    pub(crate) config: RwLock<ClientConfig>,
    pub(crate) visitor_cache: tokio::sync::Mutex<Option<(String, Instant)>>,
    pub(crate) ios_visitor: Mutex<String>,
    pub(crate) stream_cache: Mutex<HashMap<String, (StreamInfo, Instant)>>,
    pub(crate) inflight_streams: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub(crate) po_provider: Arc<dyn PoTokenProvider>,
    pub(crate) auth: RwLock<auth::AuthSession>,
    pub(crate) sts_cache: tokio::sync::Mutex<Option<(u64, Instant)>>,
    pub(crate) history_removal_tokens: Mutex<HashMap<String, String>>,
    pub(crate) tv_refresh_lock: tokio::sync::Mutex<()>,
    pub(crate) auth_dirty: std::sync::atomic::AtomicBool,
    pub(crate) studio_oauth: RwLock<Option<studio::StudioOAuthTokens>>,
    pub(crate) studio_refresh_lock: tokio::sync::Mutex<()>,
    pub(crate) studio_oauth_dirty: std::sync::atomic::AtomicBool,
    pub(crate) studio_bootstrap: RwLock<Option<(Instant, studio::StudioWebBootstrap)>>,
}

#[derive(Clone)]
pub struct YtClient {
    pub(crate) inner: Arc<YtClientInner>,
}

impl YtClient {
    pub fn new(config: ClientConfig) -> Result<Self> {
        Self::with_po_provider(config, Arc::new(ColdStartPoTokenProvider))
    }

    pub fn with_po_provider(
        config: ClientConfig,
        po_provider: Arc<dyn PoTokenProvider>,
    ) -> Result<Self> {
        let http = build_http_client(&config)?;
        Ok(Self {
            inner: Arc::new(YtClientInner {
                http: RwLock::new(http),
                config: RwLock::new(config),
                visitor_cache: tokio::sync::Mutex::new(None),
                ios_visitor: Mutex::new(String::new()),
                stream_cache: Mutex::new(HashMap::new()),
                inflight_streams: Mutex::new(HashMap::new()),
                po_provider,
                auth: RwLock::new(auth::AuthSession::default()),
                sts_cache: tokio::sync::Mutex::new(None),
                history_removal_tokens: Mutex::new(HashMap::new()),
                tv_refresh_lock: tokio::sync::Mutex::new(()),
                auth_dirty: std::sync::atomic::AtomicBool::new(false),
                studio_oauth: RwLock::new(None),
                studio_refresh_lock: tokio::sync::Mutex::new(()),
                studio_oauth_dirty: std::sync::atomic::AtomicBool::new(false),
                studio_bootstrap: RwLock::new(None),
            }),
        })
    }

    pub fn take_auth_dirty(&self) -> bool {
        self.inner
            .auth_dirty
            .swap(false, std::sync::atomic::Ordering::AcqRel)
    }

    pub(crate) fn set_auth_dirty(&self, dirty: bool) {
        self.inner
            .auth_dirty
            .store(dirty, std::sync::atomic::Ordering::Release);
    }

    pub fn take_studio_oauth_dirty(&self) -> bool {
        self.inner
            .studio_oauth_dirty
            .swap(false, std::sync::atomic::Ordering::AcqRel)
    }

    pub(crate) fn set_studio_oauth_dirty(&self, dirty: bool) {
        self.inner
            .studio_oauth_dirty
            .store(dirty, std::sync::atomic::Ordering::Release);
    }

    pub fn http_client(&self) -> reqwest::Client {
        self.inner.http.read().clone()
    }

    pub fn config(&self) -> ClientConfig {
        self.inner.config.read().clone()
    }

    pub fn update_config(&self, new_config: ClientConfig) -> Result<()> {
        let rebuild_http = {
            let cur = self.inner.config.read();
            cur.ipv4_only != new_config.ipv4_only
                || cur.proxy_url != new_config.proxy_url
                || cur.timeout_secs != new_config.timeout_secs
        };
        if rebuild_http {
            let next_http = build_http_client(&new_config)?;
            *self.inner.http.write() = next_http;
        }
        *self.inner.config.write() = new_config;
        Ok(())
    }

    pub fn po_provider(&self) -> &Arc<dyn PoTokenProvider> {
        &self.inner.po_provider
    }
}
