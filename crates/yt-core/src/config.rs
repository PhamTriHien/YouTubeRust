use crate::error::{Result, YtError};
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

pub const BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

pub const REGION_ALL: &str = "ALL";

pub fn effective_gl(region: &str) -> Option<&str> {
    let trimmed = region.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(REGION_ALL) {
        None
    } else {
        Some(trimmed)
    }
}

pub const WORLD_REGIONS: &[(&str, &str)] = &[
    ("ALL", "All regions (Global)"),
    ("VN", "Vietnam"),
    ("US", "United States"),
    ("GB", "United Kingdom"),
    ("JP", "Japan"),
    ("KR", "South Korea"),
    ("TW", "Taiwan"),
    ("HK", "Hong Kong"),
    ("TH", "Thailand"),
    ("ID", "Indonesia"),
    ("SG", "Singapore"),
    ("MY", "Malaysia"),
    ("PH", "Philippines"),
    ("IN", "India"),
    ("DE", "Germany"),
    ("FR", "France"),
    ("ES", "Spain"),
    ("IT", "Italy"),
    ("NL", "Netherlands"),
    ("PL", "Poland"),
    ("SE", "Sweden"),
    ("RU", "Russia"),
    ("UA", "Ukraine"),
    ("TR", "Turkey"),
    ("CA", "Canada"),
    ("AU", "Australia"),
    ("NZ", "New Zealand"),
    ("BR", "Brazil"),
    ("MX", "Mexico"),
    ("AR", "Argentina"),
    ("SA", "Saudi Arabia"),
    ("AE", "UAE"),
    ("EG", "Egypt"),
    ("ZA", "South Africa"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientConfig {
    pub language: String,
    pub region: String,
    pub ipv4_only: bool,
    pub proxy_url: Option<String>,
    pub timeout_secs: u64,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            language: "en".into(),
            region: REGION_ALL.into(),
            ipv4_only: false,
            proxy_url: None,
            timeout_secs: 30,
        }
    }
}

pub fn build_http_client(cfg: &ClientConfig) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .user_agent(BROWSER_UA)
        .timeout(Duration::from_secs(cfg.timeout_secs.max(5)))
        .pool_idle_timeout(Duration::from_secs(60));

    if cfg.ipv4_only {
        builder = builder.local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    }

    if let Some(raw_proxy) = cfg.proxy_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let proxy = reqwest::Proxy::all(raw_proxy)
            .map_err(|e| YtError::InvalidProxy(raw_proxy.to_string(), e.to_string()))?;
        builder = builder.proxy(proxy);
    }

    Ok(builder.build()?)
}
