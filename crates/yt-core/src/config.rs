use crate::error::{Result, YtError};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpFamily {
    V4,
    V6,
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_once(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_ip_param(raw: &str) -> Option<IpFamily> {
    let mut cur = raw.to_string();
    for _ in 0..=2 {
        if let Ok(ip) = cur.parse::<IpAddr>() {
            return Some(match ip {
                IpAddr::V4(_) => IpFamily::V4,
                IpAddr::V6(_) => IpFamily::V6,
            });
        }
        if !cur.contains('%') {
            break;
        }
        let next = percent_decode_once(&cur);
        if next == cur {
            break;
        }
        cur = next;
    }
    None
}

pub fn extract_url_ip_family(raw_url: &str) -> Option<IpFamily> {
    let parsed = url::Url::parse(raw_url).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k == "ip"
            && let Some(family) = parse_ip_param(&v)
        {
            return Some(family);
        }
    }
    let mut segments = parsed.path_segments()?;
    while let Some(seg) = segments.next() {
        if seg == "ip"
            && let Some(val) = segments.next()
            && let Some(family) = parse_ip_param(val)
        {
            return Some(family);
        }
    }
    None
}

#[derive(Clone)]
pub struct StreamHttpClients {
    default: reqwest::Client,
    ipv4: Option<reqwest::Client>,
    ipv6: Option<reqwest::Client>,
}

impl StreamHttpClients {
    pub fn single(client: reqwest::Client) -> Self {
        Self {
            default: client,
            ipv4: None,
            ipv6: None,
        }
    }

    pub fn default_client(&self) -> reqwest::Client {
        self.default.clone()
    }

    pub fn ipv4_client(&self) -> Option<reqwest::Client> {
        self.ipv4.clone()
    }

    pub fn client_for_url(&self, url: &str) -> (reqwest::Client, bool) {
        match extract_url_ip_family(url) {
            Some(IpFamily::V4) => {
                if let Some(c) = self.ipv4.as_ref() {
                    return (c.clone(), true);
                }
            }
            Some(IpFamily::V6) => {
                if let Some(c) = self.ipv6.as_ref() {
                    return (c.clone(), true);
                }
            }
            None => {}
        }
        (self.default.clone(), false)
    }
}

fn effective_proxy<'a>(cfg: &'a ClientConfig, system_proxy: Option<&'a str>) -> Option<&'a str> {
    cfg.proxy_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| system_proxy.map(str::trim).filter(|s| !s.is_empty()))
}

fn build_client_inner(
    cfg: &ClientConfig,
    system_proxy: Option<&str>,
    total_timeout: Option<Duration>,
    bind_family: Option<IpFamily>,
) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .user_agent(BROWSER_UA)
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(20))
        .pool_max_idle_per_host(2)
        .pool_idle_timeout(Duration::from_secs(15))
        .tcp_keepalive(Duration::from_secs(15))
        .http2_keep_alive_interval(Some(Duration::from_secs(15)))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(true)
        .http2_adaptive_window(true);

    if let Some(t) = total_timeout {
        builder = builder.timeout(t);
    }

    let proxy_url = effective_proxy(cfg, system_proxy);
    if let Some(raw_proxy) = proxy_url {
        let proxy = reqwest::Proxy::all(raw_proxy)
            .map_err(|e| YtError::InvalidProxy(raw_proxy.to_string(), e.to_string()))?
            .no_proxy(reqwest::NoProxy::from_string("127.0.0.1,localhost,::1"));
        builder = builder.proxy(proxy);
    }

    if cfg.ipv4_only {
        builder = builder.local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    } else if proxy_url.is_none() {
        match bind_family {
            Some(IpFamily::V4) => {
                builder = builder.local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
            }
            Some(IpFamily::V6) => {
                builder = builder.local_address(IpAddr::V6(Ipv6Addr::UNSPECIFIED));
            }
            None => {}
        }
    }

    Ok(builder.build()?)
}

fn build_clients(
    cfg: &ClientConfig,
    system_proxy: Option<&str>,
    total_timeout: Option<Duration>,
    include_ipv6: bool,
) -> Result<StreamHttpClients> {
    let default = build_client_inner(cfg, system_proxy, total_timeout, None)?;
    let (ipv4, ipv6) = if !cfg.ipv4_only && effective_proxy(cfg, system_proxy).is_none() {
        (
            build_client_inner(cfg, system_proxy, total_timeout, Some(IpFamily::V4)).ok(),
            include_ipv6
                .then(|| {
                    build_client_inner(cfg, system_proxy, total_timeout, Some(IpFamily::V6)).ok()
                })
                .flatten(),
        )
    } else {
        (None, None)
    };
    Ok(StreamHttpClients {
        default,
        ipv4,
        ipv6,
    })
}

pub fn build_http_client(cfg: &ClientConfig) -> Result<reqwest::Client> {
    build_client_inner(
        cfg,
        None,
        Some(Duration::from_secs(cfg.timeout_secs.max(5))),
        None,
    )
}

pub fn build_api_http_clients(
    cfg: &ClientConfig,
    system_proxy: Option<&str>,
) -> Result<StreamHttpClients> {
    build_clients(
        cfg,
        system_proxy,
        Some(Duration::from_secs(cfg.timeout_secs.max(5))),
        false,
    )
}

pub fn build_stream_http_clients(
    cfg: &ClientConfig,
    system_proxy: Option<&str>,
) -> Result<StreamHttpClients> {
    build_clients(cfg, system_proxy, None, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_url_ip_family_parses_query_and_path() {
        assert_eq!(
            extract_url_ip_family("https://r1.googlevideo.com/videoplayback?ip=203.0.113.5&itag=18"),
            Some(IpFamily::V4)
        );
        assert_eq!(
            extract_url_ip_family(
                "https://r1.googlevideo.com/videoplayback?ip=2001%3Adb8%3A%3A1&itag=18"
            ),
            Some(IpFamily::V6)
        );
        assert_eq!(
            extract_url_ip_family(
                "https://r1.googlevideo.com/videoplayback?ip=2001%253Adb8%253A%253A1&itag=18"
            ),
            Some(IpFamily::V6)
        );
        assert_eq!(
            extract_url_ip_family(
                "https://manifest.googlevideo.com/api/manifest/hls_variant/ip/203.0.113.5/expire/1"
            ),
            Some(IpFamily::V4)
        );
        assert_eq!(
            extract_url_ip_family(
                "https://manifest.googlevideo.com/api/manifest/hls_variant/ip/2001%3Adb8%3A%3A1/expire/1"
            ),
            Some(IpFamily::V6)
        );
        assert_eq!(
            extract_url_ip_family(
                "https://manifest.googlevideo.com/api/manifest/hls_variant/ip/2001:db8::1/expire/1"
            ),
            Some(IpFamily::V6)
        );
        assert_eq!(
            extract_url_ip_family("https://r1.googlevideo.com/videoplayback?itag=18"),
            None
        );
    }

    #[test]
    fn build_api_http_clients_omits_ipv6_pool() {
        let clients = build_api_http_clients(&ClientConfig::default(), None).unwrap();
        assert!(clients.ipv6.is_none());
        assert!(!clients.client_for_url("https://r1.googlevideo.com/videoplayback?ip=2001:db8::1").1);
    }
}
