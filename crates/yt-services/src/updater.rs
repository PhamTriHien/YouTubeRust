use crate::{ServiceError, ServicesClient};
use crc32fast::Hasher as Crc32Hasher;
use flate2::read::{DeflateDecoder, GzDecoder};
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use url::Url;

pub const GITHUB_REPO: &str = "PhamTriHien/YouTubeRust";
pub const LATEST_RELEASE_API_URL: &str =
    "https://api.github.com/repos/PhamTriHien/YouTubeRust/releases/latest";
pub const RELEASES_PAGE_URL: &str = "https://github.com/PhamTriHien/YouTubeRust/releases/latest";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const PROGRESS_NOTIFY_INTERVAL_BYTES: u64 = 64 * 1024;
const MAX_ARCHIVE_CONTROL_BLOCK_BYTES: u64 = 64 * 1024;
const WINDOWS_SIDECAR_DLL_NAME: &str = "libmpv-2.dll";
const ZIP_LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
const ZIP_CENTRAL_HEADER_SIG: u32 = 0x0201_4b50;
const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_EOCD_MIN_LEN: usize = 22;
const ZIP_MAX_COMMENT_LEN: usize = 65_535;
const ZIP_METHOD_STORED: u16 = 0;
const ZIP_METHOD_DEFLATE: u16 = 8;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static RELEASE_ETAG_CACHE: Mutex<Option<(String, UpdateCheckOutcome)>> = Mutex::new(None);

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum UpdateTarget {
    WindowsX86_64,
    LinuxX86_64,
    MacOsArm64,
    MacOsX86_64,
    AndroidArm64,
    IosArm64,
    Other,
}

impl UpdateTarget {
    pub fn current_platform() -> Self {
        if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
            Self::WindowsX86_64
        } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            Self::LinuxX86_64
        } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            Self::MacOsArm64
        } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            Self::MacOsX86_64
        } else if cfg!(all(target_os = "android", target_arch = "aarch64")) {
            Self::AndroidArm64
        } else if cfg!(all(target_os = "ios", target_arch = "aarch64")) {
            Self::IosArm64
        } else {
            Self::Other
        }
    }

    pub fn expected_asset_name(&self, tag: &str) -> Option<String> {
        match self {
            Self::WindowsX86_64 => Some(format!("YouTubeRust-{tag}-windows-x86_64.zip")),
            Self::LinuxX86_64 => Some(format!("YouTubeRust-{tag}-linux-x86_64.tar.gz")),
            Self::MacOsArm64 => Some(format!("YouTubeRust-{tag}-macos-arm64.dmg")),
            Self::MacOsX86_64 => Some(format!("YouTubeRust-{tag}-macos-x86_64.dmg")),
            Self::AndroidArm64 => Some(format!("YouTubeRust-{tag}-android-arm64.apk")),
            Self::IosArm64 => Some(format!("YouTubeRust-{tag}-ios-arm64.ipa")),
            Self::Other => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub name: String,
    pub body: String,
    pub html_url: String,
    pub published_at: Option<String>,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub asset_size: Option<u64>,
    pub checksums_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate {
        current_version: String,
        latest_tag: String,
    },
    UpdateAvailable(ReleaseInfo),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum UpdateStage {
    Downloading,
    Verifying,
    Extracting,
    Installing,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateProgress {
    pub stage: UpdateStage,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum InstalledAction {
    WindowsSwapScheduled {
        script_path: PathBuf,
    },
    LinuxReplacedRestart,
    DownloadedFile {
        path: PathBuf,
        needs_android_install: bool,
        open_with_os: bool,
    },
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

pub fn parse_semver(v: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let trimmed = v.trim();
    let stripped = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed);
    let without_build = match stripped.split_once('+') {
        Some((_, "")) => return None,
        Some((left, _)) => left,
        None => stripped,
    };
    let (core, pre) = match without_build.split_once('-') {
        Some((_, "")) => return None,
        Some((c, p)) => {
            if p.split('.').any(str::is_empty) {
                return None;
            }
            (c, Some(p.to_string()))
        }
        None => (without_build, None),
    };

    let mut parts = core.split('.');
    let major = parse_numeric_part(parts.next()?)?;
    let minor = parse_numeric_part(parts.next()?)?;
    let patch = parse_numeric_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }

    Some((major, minor, patch, pre))
}

fn parse_numeric_part(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

fn cmp_prerelease_ident(a: &str, b: &str) -> Ordering {
    let a_num = a.bytes().all(|c| c.is_ascii_digit());
    let b_num = b.bytes().all(|c| c.is_ascii_digit());
    match (a_num, b_num) {
        (true, true) => {
            let a_trim = a.trim_start_matches('0');
            let b_trim = b.trim_start_matches('0');
            a_trim.len().cmp(&b_trim.len()).then_with(|| a_trim.cmp(b_trim))
        }
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.cmp(b),
    }
}

fn cmp_prerelease(a: &Option<String>, b: &Option<String>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(ap), Some(bp)) => {
            let mut ai = ap.split('.');
            let mut bi = bp.split('.');
            loop {
                match (ai.next(), bi.next()) {
                    (None, None) => return Ordering::Equal,
                    (Some(_), None) => return Ordering::Greater,
                    (None, Some(_)) => return Ordering::Less,
                    (Some(x), Some(y)) => {
                        let ord = cmp_prerelease_ident(x, y);
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                }
            }
        }
    }
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let Some((c_maj, c_min, c_pat, c_pre)) = parse_semver(current) else {
        return false;
    };
    let Some((l_maj, l_min, l_pat, l_pre)) = parse_semver(latest) else {
        return false;
    };
    match (l_maj, l_min, l_pat).cmp(&(c_maj, c_min, c_pat)) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => cmp_prerelease(&l_pre, &c_pre) == Ordering::Greater,
    }
}

pub fn parse_sha256sums(content: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || !line.is_char_boundary(64) {
            continue;
        }
        let hash_part = &line[..64];
        if !hash_part.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let rest = &line[64..];
        if !rest.starts_with([' ', '\t']) {
            continue;
        }
        let mut filename = rest.trim_start_matches([' ', '\t']);
        filename = filename.strip_prefix('*').unwrap_or(filename);
        while let Some(stripped) = filename.strip_prefix("./") {
            filename = stripped;
        }
        if filename.is_empty() {
            continue;
        }
        map.insert(filename.to_string(), hash_part.to_ascii_lowercase());
    }
    map
}

fn parse_github_release_outcome(
    gh: GitHubRelease,
    target: UpdateTarget,
    current_version: &str,
) -> crate::Result<UpdateCheckOutcome> {
    if gh.draft || gh.prerelease {
        return Ok(UpdateCheckOutcome::UpToDate {
            current_version: current_version.to_string(),
            latest_tag: gh.tag_name,
        });
    }
    if gh.tag_name.trim().is_empty() {
        return Err(ServiceError::Update(
            "latest release response missing tag_name".into(),
        ));
    }
    if !is_newer_version(current_version, &gh.tag_name) {
        return Ok(UpdateCheckOutcome::UpToDate {
            current_version: current_version.to_string(),
            latest_tag: gh.tag_name,
        });
    }

    let matched_asset = select_platform_asset(&gh.assets, &gh.tag_name, target);
    let checksums_url = gh
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS.txt")
        .map(|a| a.browser_download_url.clone());

    let version = gh
        .tag_name
        .trim()
        .strip_prefix(['v', 'V'])
        .unwrap_or(gh.tag_name.trim())
        .to_string();

    let name = gh
        .name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| gh.tag_name.clone());
    let html_url = gh
        .html_url
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| RELEASES_PAGE_URL.to_string());

    Ok(UpdateCheckOutcome::UpdateAvailable(ReleaseInfo {
        tag_name: gh.tag_name,
        version,
        name,
        body: gh.body.unwrap_or_default(),
        html_url,
        published_at: gh.published_at,
        asset_name: matched_asset.map(|a| a.name.clone()),
        asset_url: matched_asset.map(|a| a.browser_download_url.clone()),
        asset_size: matched_asset.map(|a| a.size),
        checksums_url,
    }))
}

fn select_platform_asset<'a>(
    assets: &'a [GitHubAsset],
    tag: &str,
    target: UpdateTarget,
) -> Option<&'a GitHubAsset> {
    let expected = target.expected_asset_name(tag)?;
    if let Some(asset) = assets.iter().find(|a| a.name == expected) {
        return Some(asset);
    }
    if target == UpdateTarget::LinuxX86_64 {
        let deb_name = format!("YouTubeRust-{tag}-linux-x86_64.deb");
        return assets.iter().find(|a| a.name == deb_name);
    }
    None
}

fn validate_safe_filename(name: &str) -> crate::Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\0')
    {
        return Err(ServiceError::InvalidInput(format!(
            "unsafe asset filename: {name}"
        )));
    }
    Ok(())
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn format_wait_secs(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        let mins = secs.div_ceil(60);
        format!("{mins}m")
    } else {
        let hrs = secs / 3600;
        let rem_mins = (secs % 3600).div_ceil(60);
        if rem_mins == 0 {
            format!("{hrs}h")
        } else {
            format!("{hrs}h {rem_mins}m")
        }
    }
}

fn parse_rate_limit_error(
    status: u16,
    headers: &reqwest::header::HeaderMap,
    body: &str,
) -> Option<String> {
    let retry_after = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let reset_ts = headers
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    let remaining_zero = headers
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.trim() == "0");
    let body_mentions_limit = body.to_ascii_lowercase().contains("rate limit");

    if status != 429 && retry_after.is_none() && !remaining_zero && reset_ts.is_none() && !body_mentions_limit {
        return None;
    }

    if let Some(ra) = retry_after {
        if let Ok(secs) = ra.parse::<u64>() {
            return Some(if secs == 0 {
                "GitHub API rate limit exceeded. Try again shortly.".into()
            } else {
                format!(
                    "GitHub API rate limit exceeded. Try again in {}.",
                    format_wait_secs(secs)
                )
            });
        }
        return Some(format!(
            "GitHub API rate limit exceeded. Try again after {ra}."
        ));
    }

    if let Some(reset) = reset_ts {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let wait = reset.saturating_sub(now);
        return Some(if wait == 0 {
            "GitHub API rate limit exceeded. Try again shortly.".into()
        } else {
            format!(
                "GitHub API rate limit exceeded. Try again in {}.",
                format_wait_secs(wait)
            )
        });
    }

    Some(format!(
        "GitHub API rate limit exceeded (HTTP {status}). Try again later."
    ))
}

fn is_transient_http_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

fn hash_file_sha256(path: &Path) -> std::io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((encode_hex_lower(&hasher.finalize()), total))
}

async fn hash_file_sha256_async(path: PathBuf) -> Option<(String, u64)> {
    tokio::task::spawn_blocking(move || hash_file_sha256(&path))
        .await
        .ok()
        .and_then(Result::ok)
}

impl ServicesClient {
    pub async fn check_for_update(&self) -> crate::Result<UpdateCheckOutcome> {
        self.check_for_update_at(
            LATEST_RELEASE_API_URL,
            UpdateTarget::current_platform(),
            CURRENT_VERSION,
            &RELEASE_ETAG_CACHE,
        )
        .await
    }

    async fn check_for_update_at(
        &self,
        api_url: &str,
        target: UpdateTarget,
        current_version: &str,
        cache: &Mutex<Option<(String, UpdateCheckOutcome)>>,
    ) -> crate::Result<UpdateCheckOutcome> {
        let cached_etag = cache.lock().as_ref().map(|(etag, _)| etag.clone());
        let client = self.http();
        let mut req = client
            .get(api_url)
            .timeout(Duration::from_secs(20))
            .header(
                reqwest::header::USER_AGENT,
                format!("YouTubeRust/{CURRENT_VERSION}"),
            )
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(ref etag) = cached_etag {
            req = req.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let headers = resp.headers().clone();

        if status == reqwest::StatusCode::NOT_MODIFIED {
            if let Some((_, outcome)) = cache.lock().as_ref() {
                return Ok(outcome.clone());
            }
            return Err(ServiceError::Update(
                "GitHub API returned 304 Not Modified without a cached release".into(),
            ));
        }

        let body = resp.text().await?;
        if matches!(status.as_u16(), 403 | 429)
            && let Some(msg) = parse_rate_limit_error(status.as_u16(), &headers, &body)
        {
            return Err(ServiceError::Update(msg));
        }
        if !status.is_success() {
            return Err(ServiceError::HttpStatus {
                status: status.as_u16(),
                url: api_url.to_string(),
                body: body.chars().take(300).collect(),
            });
        }

        let gh: GitHubRelease = serde_json::from_str(&body)?;
        let outcome = parse_github_release_outcome(gh, target, current_version)?;
        if let Some(etag) = headers
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            *cache.lock() = Some((etag.to_string(), outcome.clone()));
        }
        Ok(outcome)
    }

    pub async fn download_and_verify_update<F>(
        &self,
        release: &ReleaseInfo,
        updates_dir: &Path,
        mut on_progress: F,
    ) -> crate::Result<PathBuf>
    where
        F: FnMut(UpdateProgress) + Send,
    {
        let asset_name = release
            .asset_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ServiceError::InvalidInput("release does not contain an asset for this platform".into())
            })?;
        let asset_url = release
            .asset_url
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ServiceError::InvalidInput("release asset download URL is missing".into())
            })?;
        let checksums_url = release
            .checksums_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ServiceError::Update(
                    "Release is missing SHA256SUMS.txt integrity manifest".into(),
                )
            })?;

        validate_safe_filename(asset_name)?;
        let parsed_url = Url::parse(asset_url)?;
        if !matches!(parsed_url.scheme(), "http" | "https") {
            return Err(ServiceError::InvalidInput(format!(
                "unsupported asset URL scheme: {}",
                parsed_url.scheme()
            )));
        }
        let parsed_cs_url = Url::parse(checksums_url)?;
        if !matches!(parsed_cs_url.scheme(), "http" | "https") {
            return Err(ServiceError::InvalidInput(format!(
                "unsupported checksums URL scheme: {}",
                parsed_cs_url.scheme()
            )));
        }

        tokio::fs::create_dir_all(updates_dir).await?;
        let part_path = updates_dir.join(format!("{asset_name}.part"));
        let final_path = updates_dir.join(asset_name);

        let client = self.http();
        let expected_hex = fetch_expected_sha256(&client, &parsed_cs_url, asset_name).await?;

        if final_path.is_file()
            && let Some((existing_hex, existing_size)) = hash_file_sha256_async(final_path.clone()).await
            && existing_hex == expected_hex
        {
            on_progress(UpdateProgress {
                stage: UpdateStage::Verifying,
                downloaded_bytes: existing_size,
                total_bytes: Some(existing_size),
            });
            let _ = tokio::fs::remove_file(&part_path).await;
            tracing::info!(
                tag = %release.tag_name,
                asset = %asset_name,
                path = %final_path.display(),
                "reusing verified cached update package"
            );
            return Ok(final_path);
        }

        if part_path.is_file()
            && let Some((part_hex, part_size)) = hash_file_sha256_async(part_path.clone()).await
            && part_hex == expected_hex
        {
            on_progress(UpdateProgress {
                stage: UpdateStage::Verifying,
                downloaded_bytes: part_size,
                total_bytes: Some(part_size),
            });
            tokio::fs::rename(&part_path, &final_path).await?;
            tracing::info!(
                tag = %release.tag_name,
                asset = %asset_name,
                path = %final_path.display(),
                "promoted verified partial update package"
            );
            return Ok(final_path);
        }

        let (actual_hex, downloaded_bytes, total_bytes) = match download_asset_part(
            &client,
            &parsed_url,
            release.asset_size,
            &part_path,
            &mut on_progress,
        )
        .await
        {
            Ok(res) => res,
            Err(err) => {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(err);
            }
        };

        on_progress(UpdateProgress {
            stage: UpdateStage::Verifying,
            downloaded_bytes,
            total_bytes,
        });

        if actual_hex != expected_hex {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(ServiceError::Update(format!(
                "SHA-256 mismatch for {asset_name}: expected {expected_hex}, got {actual_hex}"
            )));
        }

        if let Err(err) = tokio::fs::rename(&part_path, &final_path).await {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(err.into());
        }

        tracing::info!(
            tag = %release.tag_name,
            asset = %asset_name,
            path = %final_path.display(),
            "downloaded and verified update package"
        );
        Ok(final_path)
    }
}

async fn fetch_expected_sha256(
    client: &reqwest::Client,
    cs_url: &Url,
    asset_name: &str,
) -> crate::Result<String> {
    let url_str = cs_url.to_string();
    for attempt in 0..2 {
        let resp = match client
            .get(cs_url.clone())
            .timeout(Duration::from_secs(30))
            .header(
                reqwest::header::USER_AGENT,
                format!("YouTubeRust/{CURRENT_VERSION}"),
            )
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) if attempt == 0 && !e.is_builder() => {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let cs_status = resp.status();
        let cs_body = match resp.text().await {
            Ok(t) => t,
            Err(e) if attempt == 0 && !e.is_builder() => {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        if !cs_status.is_success() {
            if attempt == 0 && is_transient_http_status(cs_status.as_u16()) {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
            return Err(ServiceError::HttpStatus {
                status: cs_status.as_u16(),
                url: url_str,
                body: cs_body.chars().take(300).collect(),
            });
        }
        let sums = parse_sha256sums(&cs_body);
        let expected_hex = sums.get(asset_name).ok_or_else(|| {
            ServiceError::Update(format!(
                "SHA256SUMS.txt does not contain checksum for {asset_name}"
            ))
        })?;
        return Ok(expected_hex.clone());
    }
    Err(ServiceError::Update(
        "failed to fetch SHA256SUMS.txt after retry".into(),
    ))
}

async fn download_asset_part<F>(
    client: &reqwest::Client,
    asset_url: &Url,
    fallback_size: Option<u64>,
    part_path: &Path,
    on_progress: &mut F,
) -> crate::Result<(String, u64, Option<u64>)>
where
    F: FnMut(UpdateProgress) + Send,
{
    let url_str = asset_url.to_string();
    for attempt in 0..2 {
        let resp = match client
            .get(asset_url.clone())
            .timeout(Duration::from_secs(600))
            .header(
                reqwest::header::USER_AGENT,
                format!("YouTubeRust/{CURRENT_VERSION}"),
            )
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) if attempt == 0 && !e.is_builder() => {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
            Err(e) => return Err(e.into()),
        };

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            if attempt == 0 && is_transient_http_status(status.as_u16()) {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
            return Err(ServiceError::HttpStatus {
                status: status.as_u16(),
                url: url_str,
                body: body.chars().take(300).collect(),
            });
        }

        let total_bytes = resp.content_length().or(fallback_size);
        let file = tokio::fs::File::create(part_path).await?;
        let mut writer = tokio::io::BufWriter::with_capacity(256 * 1024, file);
        let mut hasher = Sha256::new();
        let mut downloaded_bytes: u64 = 0;
        let mut last_reported_bytes: u64 = 0;

        on_progress(UpdateProgress {
            stage: UpdateStage::Downloading,
            downloaded_bytes: 0,
            total_bytes,
        });

        let mut stream = resp.bytes_stream();
        let mut stream_err: Option<reqwest::Error> = None;
        while let Some(chunk_res) = stream.next().await {
            match chunk_res {
                Ok(chunk) => {
                    hasher.update(&chunk);
                    writer.write_all(&chunk).await?;
                    downloaded_bytes += chunk.len() as u64;
                    if downloaded_bytes - last_reported_bytes >= PROGRESS_NOTIFY_INTERVAL_BYTES {
                        last_reported_bytes = downloaded_bytes;
                        on_progress(UpdateProgress {
                            stage: UpdateStage::Downloading,
                            downloaded_bytes,
                            total_bytes,
                        });
                    }
                }
                Err(e) => {
                    stream_err = Some(e);
                    break;
                }
            }
        }

        if let Some(e) = stream_err {
            drop(writer);
            let _ = tokio::fs::remove_file(part_path).await;
            if attempt == 0 && !e.is_builder() {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
            return Err(e.into());
        }

        if downloaded_bytes != last_reported_bytes {
            on_progress(UpdateProgress {
                stage: UpdateStage::Downloading,
                downloaded_bytes,
                total_bytes,
            });
        }

        writer.flush().await?;
        drop(writer);
        return Ok((encode_hex_lower(&hasher.finalize()), downloaded_bytes, total_bytes));
    }
    Err(ServiceError::Update(
        "failed to download update asset after retry".into(),
    ))
}

fn normalize_archive_entry_path(raw: &str) -> crate::Result<String> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(ServiceError::Update("empty or invalid archive entry path".into()));
    }
    let normalized = raw.replace('\\', "/");
    let bytes = normalized.as_bytes();
    if normalized.starts_with('/')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
        return Err(ServiceError::Update(format!(
            "archive entry has absolute path: {raw}"
        )));
    }
    let mut trimmed = normalized.as_str();
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    if trimmed.split('/').any(|seg| seg == "..") {
        return Err(ServiceError::Update(format!(
            "archive entry attempts path traversal: {raw}"
        )));
    }
    Ok(trimmed.to_string())
}

fn entry_matches_target(normalized_path: &str, target_basename: &str) -> bool {
    if normalized_path.is_empty() || normalized_path.ends_with('/') {
        return false;
    }
    normalized_path == target_basename
        || normalized_path.rsplit('/').next() == Some(target_basename)
}

fn with_staged_dest<F>(dest_path: &Path, write_fn: F) -> crate::Result<()>
where
    F: FnOnce(&mut File) -> crate::Result<()>,
{
    let parent = dest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;

    let seq = TEMP_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
    let base_name = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("extract");
    let tmp_path = parent.join(format!(".{base_name}.{}.{seq}.tmp", std::process::id()));

    let write_res = (|| -> crate::Result<()> {
        let mut file = File::create(&tmp_path)?;
        write_fn(&mut file)?;
        file.flush()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = std::fs::rename(&tmp_path, dest_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    Ok(())
}

fn read_u16_le(buf: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([buf[offset], buf[offset + 1]])
}

fn read_u32_le(buf: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
}

struct ZipEntryMeta {
    method: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
}

fn find_zip_eocd(file: &mut File, file_len: u64) -> crate::Result<(u16, u64, u64)> {
    if file_len < ZIP_EOCD_MIN_LEN as u64 {
        return Err(ServiceError::Update("invalid ZIP archive: file too small".into()));
    }
    let tail_len = file_len.min((ZIP_EOCD_MIN_LEN + ZIP_MAX_COMMENT_LEN) as u64) as usize;
    let tail_start = file_len - tail_len as u64;
    file.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)?;

    for idx in (0..=tail_len - ZIP_EOCD_MIN_LEN).rev() {
        if read_u32_le(&tail, idx) != ZIP_EOCD_SIG {
            continue;
        }
        let comment_len = read_u16_le(&tail, idx + 20) as usize;
        if idx + ZIP_EOCD_MIN_LEN + comment_len != tail_len {
            continue;
        }
        let disk_num = read_u16_le(&tail, idx + 4);
        let cd_disk = read_u16_le(&tail, idx + 6);
        if disk_num != 0 || cd_disk != 0 {
            return Err(ServiceError::Update(
                "multi-disk ZIP archives are not supported".into(),
            ));
        }
        let total_entries = read_u16_le(&tail, idx + 10);
        let cd_size = read_u32_le(&tail, idx + 12) as u64;
        let cd_offset = read_u32_le(&tail, idx + 16) as u64;
        if total_entries == u16::MAX || cd_size == u32::MAX as u64 || cd_offset == u32::MAX as u64 {
            return Err(ServiceError::Update(
                "ZIP64 archives are not supported".into(),
            ));
        }
        if cd_offset.saturating_add(cd_size) > tail_start + idx as u64 {
            return Err(ServiceError::Update(
                "invalid ZIP central directory offset or size".into(),
            ));
        }
        return Ok((total_entries, cd_size, cd_offset));
    }

    Err(ServiceError::Update(
        "ZIP end-of-central-directory signature not found".into(),
    ))
}

fn find_zip_entry(
    cd_buf: &[u8],
    total_entries: u16,
    target_basename: &str,
) -> crate::Result<Option<ZipEntryMeta>> {
    let mut pos = 0usize;
    let mut matched: Option<ZipEntryMeta> = None;

    for _ in 0..total_entries {
        if pos + 46 > cd_buf.len() {
            return Err(ServiceError::Update("truncated ZIP central directory".into()));
        }
        if read_u32_le(cd_buf, pos) != ZIP_CENTRAL_HEADER_SIG {
            return Err(ServiceError::Update(
                "invalid ZIP central directory header signature".into(),
            ));
        }
        let flags = read_u16_le(cd_buf, pos + 8);
        let method = read_u16_le(cd_buf, pos + 10);
        let crc32 = read_u32_le(cd_buf, pos + 16);
        let compressed_size = read_u32_le(cd_buf, pos + 20) as u64;
        let uncompressed_size = read_u32_le(cd_buf, pos + 24) as u64;
        let fname_len = read_u16_le(cd_buf, pos + 28) as usize;
        let extra_len = read_u16_le(cd_buf, pos + 30) as usize;
        let comment_len = read_u16_le(cd_buf, pos + 32) as usize;
        let local_header_offset = read_u32_le(cd_buf, pos + 42) as u64;

        let name_start = pos + 46;
        let next_pos = name_start + fname_len + extra_len + comment_len;
        if next_pos > cd_buf.len() {
            return Err(ServiceError::Update(
                "truncated ZIP central directory entry".into(),
            ));
        }
        let raw_name = String::from_utf8_lossy(&cd_buf[name_start..name_start + fname_len]);
        let normalized = normalize_archive_entry_path(&raw_name)?;

        if matched.is_none() && entry_matches_target(&normalized, target_basename) {
            if flags & 0x0001 != 0 {
                return Err(ServiceError::Update(
                    "encrypted ZIP entries are not supported".into(),
                ));
            }
            if compressed_size == u32::MAX as u64
                || uncompressed_size == u32::MAX as u64
                || local_header_offset == u32::MAX as u64
            {
                return Err(ServiceError::Update(
                    "ZIP64 entry sizes are not supported".into(),
                ));
            }
            matched = Some(ZipEntryMeta {
                method,
                crc32,
                compressed_size,
                uncompressed_size,
                local_header_offset,
            });
        }
        pos = next_pos;
    }

    Ok(matched)
}

fn verify_and_write_zip_payload(
    reader: &mut dyn Read,
    out_file: &mut File,
    expected_size: u64,
    expected_crc32: u32,
) -> crate::Result<()> {
    let mut buf = [0u8; 64 * 1024];
    let mut hasher = Crc32Hasher::new();
    let mut written: u64 = 0;

    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if written > expected_size {
            return Err(ServiceError::Update(
                "ZIP entry decompressed size exceeds central directory metadata".into(),
            ));
        }
        hasher.update(&buf[..n]);
        out_file.write_all(&buf[..n])?;
    }

    if written != expected_size {
        return Err(ServiceError::Update(format!(
            "ZIP entry size mismatch: expected {expected_size} bytes, got {written}"
        )));
    }
    let actual_crc = hasher.finalize();
    if actual_crc != expected_crc32 {
        return Err(ServiceError::Update(format!(
            "ZIP entry CRC-32 mismatch: expected {expected_crc32:#010x}, got {actual_crc:#010x}"
        )));
    }
    Ok(())
}

pub fn extract_optional_zip_entry(
    zip_path: &Path,
    target_basename: &str,
    dest_path: &Path,
) -> crate::Result<Option<PathBuf>> {
    validate_safe_filename(target_basename)?;
    let mut file = File::open(zip_path)?;
    let file_len = file.metadata()?.len();

    let (total_entries, cd_size, cd_offset) = find_zip_eocd(&mut file, file_len)?;
    let cd_size_usize = usize::try_from(cd_size)
        .map_err(|_| ServiceError::Update("ZIP central directory too large".into()))?;
    file.seek(SeekFrom::Start(cd_offset))?;
    let mut cd_buf = vec![0u8; cd_size_usize];
    file.read_exact(&mut cd_buf)?;

    let Some(entry) = find_zip_entry(&cd_buf, total_entries, target_basename)? else {
        return Ok(None);
    };

    if entry.local_header_offset.saturating_add(30) > cd_offset {
        return Err(ServiceError::Update(
            "invalid ZIP local file header offset".into(),
        ));
    }
    file.seek(SeekFrom::Start(entry.local_header_offset))?;
    let mut lfh = [0u8; 30];
    file.read_exact(&mut lfh)?;
    if read_u32_le(&lfh, 0) != ZIP_LOCAL_HEADER_SIG {
        return Err(ServiceError::Update(
            "invalid ZIP local file header signature".into(),
        ));
    }
    let lfh_fname_len = read_u16_le(&lfh, 26) as u64;
    let lfh_extra_len = read_u16_le(&lfh, 28) as u64;
    let payload_offset = entry
        .local_header_offset
        .checked_add(30)
        .and_then(|v| v.checked_add(lfh_fname_len))
        .and_then(|v| v.checked_add(lfh_extra_len))
        .ok_or_else(|| ServiceError::Update("ZIP payload offset overflow".into()))?;

    if payload_offset.saturating_add(entry.compressed_size) > cd_offset {
        return Err(ServiceError::Update(
            "ZIP entry compressed data extends past central directory".into(),
        ));
    }
    file.seek(SeekFrom::Start(payload_offset))?;

    with_staged_dest(dest_path, |out_file| {
        let mut bounded = (&mut file).take(entry.compressed_size);
        match entry.method {
            ZIP_METHOD_STORED => verify_and_write_zip_payload(
                &mut bounded,
                out_file,
                entry.uncompressed_size,
                entry.crc32,
            ),
            ZIP_METHOD_DEFLATE => {
                let mut decoder = DeflateDecoder::new(bounded);
                verify_and_write_zip_payload(
                    &mut decoder,
                    out_file,
                    entry.uncompressed_size,
                    entry.crc32,
                )
            }
            method => Err(ServiceError::Update(format!(
                "unsupported ZIP compression method: {method}"
            ))),
        }
    })?;

    Ok(Some(dest_path.to_path_buf()))
}

pub fn extract_zip_entry(
    zip_path: &Path,
    target_basename: &str,
    dest_path: &Path,
) -> crate::Result<()> {
    extract_optional_zip_entry(zip_path, target_basename, dest_path)?
        .map(|_| ())
        .ok_or_else(|| {
            ServiceError::Update(format!(
                "entry '{target_basename}' not found in {}",
                zip_path.display()
            ))
        })
}

fn read_tar_header_block(reader: &mut dyn Read, buf: &mut [u8; 512]) -> crate::Result<bool> {
    let mut filled = 0usize;
    while filled < 512 {
        let n = reader.read(&mut buf[filled..])?;
        if n == 0 {
            if filled == 0 {
                return Ok(false);
            }
            return Err(ServiceError::Update(
                "truncated tar header block in archive".into(),
            ));
        }
        filled += n;
    }
    Ok(true)
}

fn parse_tar_octal(field: &[u8]) -> crate::Result<u64> {
    let s = std::str::from_utf8(field)
        .map_err(|_| ServiceError::Update("invalid UTF-8 in tar octal field".into()))?
        .trim_matches(['\0', ' ']);
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8)
        .map_err(|_| ServiceError::Update(format!("invalid octal value in tar header: {s}")))
}

fn parse_tar_size(field: &[u8]) -> crate::Result<u64> {
    if field.is_empty() {
        return Ok(0);
    }
    if field[0] & 0x80 != 0 {
        if field[0] & 0x40 != 0 {
            return Err(ServiceError::Update("negative tar entry size".into()));
        }
        let mut val: u64 = (field[0] & 0x3f) as u64;
        for &b in &field[1..] {
            val = val
                .checked_shl(8)
                .ok_or_else(|| ServiceError::Update("tar entry size overflow".into()))?
                | (b as u64);
        }
        return Ok(val);
    }
    parse_tar_octal(field)
}

fn verify_tar_header_checksum(header: &[u8; 512]) -> crate::Result<()> {
    let expected = parse_tar_octal(&header[148..156])?;
    let mut actual: u64 = 0;
    for (idx, &b) in header.iter().enumerate() {
        actual += if (148..156).contains(&idx) {
            b' ' as u64
        } else {
            b as u64
        };
    }
    if actual != expected {
        return Err(ServiceError::Update(format!(
            "tar header checksum mismatch: expected {expected}, got {actual}"
        )));
    }
    Ok(())
}

fn read_tar_cstr(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn tar_padding_bytes(size: u64) -> u64 {
    (512 - (size % 512)) % 512
}

fn read_exact_bytes_into_vec(reader: &mut dyn Read, len: u64) -> crate::Result<Vec<u8>> {
    if len > MAX_ARCHIVE_CONTROL_BLOCK_BYTES {
        return Err(ServiceError::Update(
            "tar extended header exceeds safety limit".into(),
        ));
    }
    let mut buf = vec![0u8; len as usize];
    reader.read_exact(&mut buf)?;
    Ok(buf)
}

fn skip_exact_bytes(reader: &mut dyn Read, count: u64) -> crate::Result<()> {
    if count == 0 {
        return Ok(());
    }
    let copied = std::io::copy(&mut reader.take(count), &mut std::io::sink())?;
    if copied != count {
        return Err(ServiceError::Update(
            "unexpected EOF while skipping tar entry payload".into(),
        ));
    }
    Ok(())
}

fn copy_exact_bytes(
    reader: &mut dyn Read,
    out_file: &mut File,
    count: u64,
) -> crate::Result<()> {
    let copied = std::io::copy(&mut reader.take(count), out_file)?;
    if copied != count {
        return Err(ServiceError::Update(format!(
            "truncated tar entry: expected {count} bytes, got {copied}"
        )));
    }
    Ok(())
}

fn parse_pax_path(data: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(data).ok()?;
    let mut rest = text;
    while !rest.is_empty() {
        let space_idx = rest.find(' ')?;
        let len: usize = rest[..space_idx].parse().ok()?;
        if len == 0 || len > rest.len() {
            return None;
        }
        let record = &rest[space_idx + 1..len];
        if let Some(val) = record.strip_prefix("path=") {
            return Some(val.trim_end_matches('\n').to_string());
        }
        rest = &rest[len..];
    }
    None
}

pub fn extract_tar_gz_entry(
    tar_gz_path: &Path,
    target_basename: &str,
    dest_path: &Path,
) -> crate::Result<()> {
    validate_safe_filename(target_basename)?;
    let file = File::open(tar_gz_path)?;
    let mut decoder = GzDecoder::new(BufReader::new(file));
    let mut header = [0u8; 512];
    let mut next_long_name: Option<String> = None;

    while read_tar_header_block(&mut decoder, &mut header)? {
        if header.iter().all(|&b| b == 0) {
            break;
        }
        verify_tar_header_checksum(&header)?;
        let size = parse_tar_size(&header[124..136])?;
        let pad = tar_padding_bytes(size);
        let typeflag = header[156];

        if typeflag == b'L' {
            let bytes = read_exact_bytes_into_vec(&mut decoder, size)?;
            skip_exact_bytes(&mut decoder, pad)?;
            let name = String::from_utf8_lossy(&bytes)
                .trim_end_matches('\0')
                .to_string();
            next_long_name = Some(name);
            continue;
        }

        if typeflag == b'x' {
            let bytes = read_exact_bytes_into_vec(&mut decoder, size)?;
            skip_exact_bytes(&mut decoder, pad)?;
            if let Some(pax_path) = parse_pax_path(&bytes) {
                next_long_name = Some(pax_path);
            }
            continue;
        }

        if matches!(typeflag, b'K' | b'g') {
            skip_exact_bytes(&mut decoder, size.saturating_add(pad))?;
            continue;
        }

        let header_name = if let Some(override_name) = next_long_name.take() {
            override_name
        } else {
            let name = read_tar_cstr(&header[0..100]);
            let is_ustar = &header[257..262] == b"ustar";
            let prefix = if is_ustar {
                read_tar_cstr(&header[345..500])
            } else {
                String::new()
            };
            if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            }
        };

        let is_regular = typeflag == b'0' || typeflag == 0;
        let normalized = normalize_archive_entry_path(&header_name)?;
        if is_regular && entry_matches_target(&normalized, target_basename) {
            return with_staged_dest(dest_path, |out_file| {
                copy_exact_bytes(&mut decoder, out_file, size)
            });
        }

        skip_exact_bytes(&mut decoder, size.saturating_add(pad))?;
    }

    Err(ServiceError::Update(format!(
        "entry '{target_basename}' not found in {}",
        tar_gz_path.display()
    )))
}

#[cfg(any(target_os = "windows", target_os = "linux", test))]
fn is_dir_writable(dir: &Path) -> bool {
    let seq = TEMP_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
    let probe = dir.join(format!(".youtuberust-write-check-{}-{seq}", std::process::id()));
    match File::create(&probe) {
        Ok(f) => {
            drop(f);
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(any(target_os = "windows", test))]
fn validate_cmd_arg_path(path: &Path) -> crate::Result<String> {
    let s = path.to_string_lossy();
    if s.contains(['\r', '\n', '"']) {
        return Err(ServiceError::InvalidInput(format!(
            "path contains invalid characters for update script: {s}"
        )));
    }
    Ok(s.into_owned())
}

#[cfg(any(target_os = "windows", test))]
fn escape_cmd_path(path: &Path) -> crate::Result<String> {
    Ok(validate_cmd_arg_path(path)?.replace('%', "%%"))
}

#[cfg(any(target_os = "windows", test))]
fn build_windows_swap_script(
    target_exe: &Path,
    staged_exe: &Path,
    sidecar_dll: Option<(&Path, &Path)>,
    archive_path: &Path,
) -> crate::Result<String> {
    let target = escape_cmd_path(target_exe)?;
    let backup = escape_cmd_path(&PathBuf::from(format!("{}.old", target_exe.display())))?;
    let staged = escape_cmd_path(staged_exe)?;
    let archive = escape_cmd_path(archive_path)?;

    let Some((target_dll, staged_dll)) = sidecar_dll else {
        return Ok(format!(
            "@echo off\r\n\
             setlocal enableextensions\r\n\
             set \"TARGET={target}\"\r\n\
             set \"BACKUP={backup}\"\r\n\
             set \"STAGED={staged}\"\r\n\
             set \"ARCHIVE={archive}\"\r\n\
             if not exist \"%STAGED%\" exit /b 1\r\n\
             ping -n 2 127.0.0.1 >nul\r\n\
             for /L %%I in (1,1,30) do (\r\n\
               if exist \"%BACKUP%\" del /F /Q \"%BACKUP%\" >nul 2>&1\r\n\
               if not exist \"%TARGET%\" goto :moved_old\r\n\
               move /Y \"%TARGET%\" \"%BACKUP%\" >nul 2>&1\r\n\
               if not errorlevel 1 goto :moved_old\r\n\
               ping -n 2 127.0.0.1 >nul\r\n\
             )\r\n\
             exit /b 1\r\n\
             :moved_old\r\n\
             move /Y \"%STAGED%\" \"%TARGET%\" >nul 2>&1\r\n\
             if errorlevel 1 goto :rollback\r\n\
             del /F /Q \"%BACKUP%\" >nul 2>&1\r\n\
             del /F /Q \"%ARCHIVE%\" >nul 2>&1\r\n\
             start \"\" \"%TARGET%\"\r\n\
             (goto) 2>nul & del /F /Q \"%~f0\"\r\n\
             :rollback\r\n\
             if exist \"%BACKUP%\" move /Y \"%BACKUP%\" \"%TARGET%\" >nul 2>&1\r\n\
             if exist \"%TARGET%\" start \"\" \"%TARGET%\"\r\n\
             (goto) 2>nul & del /F /Q \"%~f0\"\r\n"
        ));
    };

    let dll_target = escape_cmd_path(target_dll)?;
    let dll_backup = escape_cmd_path(&PathBuf::from(format!("{}.old", target_dll.display())))?;
    let dll_staged = escape_cmd_path(staged_dll)?;

    Ok(format!(
        "@echo off\r\n\
         setlocal enableextensions\r\n\
         set \"TARGET={target}\"\r\n\
         set \"BACKUP={backup}\"\r\n\
         set \"STAGED={staged}\"\r\n\
         set \"DLL_TARGET={dll_target}\"\r\n\
         set \"DLL_BACKUP={dll_backup}\"\r\n\
         set \"DLL_STAGED={dll_staged}\"\r\n\
         set \"ARCHIVE={archive}\"\r\n\
         set \"EXE_BACKED_UP=0\"\r\n\
         set \"DLL_BACKED_UP=0\"\r\n\
         set \"DLL_STAGE_REACHED=0\"\r\n\
         if not exist \"%STAGED%\" exit /b 1\r\n\
         if not exist \"%DLL_STAGED%\" exit /b 1\r\n\
         ping -n 2 127.0.0.1 >nul\r\n\
         for /L %%I in (1,1,30) do (\r\n\
           if exist \"%BACKUP%\" del /F /Q \"%BACKUP%\" >nul 2>&1\r\n\
           if not exist \"%TARGET%\" goto :moved_old_exe\r\n\
           move /Y \"%TARGET%\" \"%BACKUP%\" >nul 2>&1\r\n\
           if not errorlevel 1 goto :moved_old_exe_backup\r\n\
           ping -n 2 127.0.0.1 >nul\r\n\
         )\r\n\
         exit /b 1\r\n\
         :moved_old_exe_backup\r\n\
         set \"EXE_BACKED_UP=1\"\r\n\
         :moved_old_exe\r\n\
         for /L %%I in (1,1,30) do (\r\n\
           if exist \"%DLL_BACKUP%\" del /F /Q \"%DLL_BACKUP%\" >nul 2>&1\r\n\
           if not exist \"%DLL_TARGET%\" goto :moved_old_dll\r\n\
           move /Y \"%DLL_TARGET%\" \"%DLL_BACKUP%\" >nul 2>&1\r\n\
           if not errorlevel 1 goto :moved_old_dll_backup\r\n\
           ping -n 2 127.0.0.1 >nul\r\n\
         )\r\n\
         goto :rollback\r\n\
         :moved_old_dll_backup\r\n\
         set \"DLL_BACKED_UP=1\"\r\n\
         :moved_old_dll\r\n\
         set \"DLL_STAGE_REACHED=1\"\r\n\
         move /Y \"%STAGED%\" \"%TARGET%\" >nul 2>&1\r\n\
         if errorlevel 1 goto :rollback\r\n\
         move /Y \"%DLL_STAGED%\" \"%DLL_TARGET%\" >nul 2>&1\r\n\
         if errorlevel 1 goto :rollback\r\n\
         if exist \"%BACKUP%\" del /F /Q \"%BACKUP%\" >nul 2>&1\r\n\
         if exist \"%DLL_BACKUP%\" del /F /Q \"%DLL_BACKUP%\" >nul 2>&1\r\n\
         del /F /Q \"%ARCHIVE%\" >nul 2>&1\r\n\
         start \"\" \"%TARGET%\"\r\n\
         (goto) 2>nul & del /F /Q \"%~f0\"\r\n\
         :rollback\r\n\
         if \"%EXE_BACKED_UP%\"==\"1\" if exist \"%BACKUP%\" move /Y \"%BACKUP%\" \"%TARGET%\" >nul 2>&1\r\n\
         if \"%DLL_BACKED_UP%\"==\"1\" if exist \"%DLL_BACKUP%\" move /Y \"%DLL_BACKUP%\" \"%DLL_TARGET%\" >nul 2>&1\r\n\
         if \"%DLL_STAGE_REACHED%\"==\"1\" if \"%DLL_BACKED_UP%\"==\"0\" if exist \"%DLL_TARGET%\" del /F /Q \"%DLL_TARGET%\" >nul 2>&1\r\n\
         if exist \"%TARGET%\" start \"\" \"%TARGET%\"\r\n\
         (goto) 2>nul & del /F /Q \"%~f0\"\r\n"
    ))
}

#[cfg(target_os = "windows")]
fn apply_windows_update(
    downloaded_path: &Path,
    updates_dir: &Path,
) -> crate::Result<InstalledAction> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let target_exe = std::env::current_exe()?;
    let Some(exe_dir) = target_exe.parent() else {
        return Ok(InstalledAction::DownloadedFile {
            path: downloaded_path.to_path_buf(),
            needs_android_install: false,
            open_with_os: false,
        });
    };
    if !is_dir_writable(exe_dir) {
        tracing::info!(
            dir = %exe_dir.display(),
            "install directory is not writable; returning archive for manual update"
        );
        return Ok(InstalledAction::DownloadedFile {
            path: downloaded_path.to_path_buf(),
            needs_android_install: false,
            open_with_os: false,
        });
    }

    std::fs::create_dir_all(updates_dir)?;
    let staged_exe = updates_dir.join("staged-YouTubeRust.exe");
    extract_zip_entry(downloaded_path, "YouTubeRust.exe", &staged_exe)?;

    let staged_dll_path = updates_dir.join(format!("staged-{WINDOWS_SIDECAR_DLL_NAME}"));
    let staged_dll = match extract_optional_zip_entry(
        downloaded_path,
        WINDOWS_SIDECAR_DLL_NAME,
        &staged_dll_path,
    ) {
        Ok(path) => path,
        Err(err) => {
            let _ = std::fs::remove_file(&staged_exe);
            return Err(err);
        }
    };
    if staged_dll.is_none() {
        let _ = std::fs::remove_file(&staged_dll_path);
    }

    let target_dll = exe_dir.join(WINDOWS_SIDECAR_DLL_NAME);
    let sidecar_dll = staged_dll
        .as_deref()
        .map(|staged| (target_dll.as_path(), staged));

    let script_path = updates_dir.join("apply_update.cmd");
    let script_content =
        build_windows_swap_script(&target_exe, &staged_exe, sidecar_dll, downloaded_path)?;
    std::fs::write(&script_path, script_content)?;

    let raw_script = validate_cmd_arg_path(&script_path)?;
    std::process::Command::new("cmd.exe")
        .arg("/S")
        .arg("/C")
        .raw_arg(format!("\"\"{raw_script}\"\""))
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;

    tracing::info!(
        script = %script_path.display(),
        with_sidecar_dll = sidecar_dll.is_some(),
        "scheduled Windows binary swap"
    );
    Ok(InstalledAction::WindowsSwapScheduled { script_path })
}

#[cfg(target_os = "linux")]
fn apply_linux_update(
    downloaded_path: &Path,
    updates_dir: &Path,
) -> crate::Result<InstalledAction> {
    use std::os::unix::fs::PermissionsExt;

    let is_tar_gz = downloaded_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|s| s.ends_with(".tar.gz"));
    if !is_tar_gz {
        return Ok(InstalledAction::DownloadedFile {
            path: downloaded_path.to_path_buf(),
            needs_android_install: false,
            open_with_os: false,
        });
    }

    let current_exe = std::env::current_exe()?;
    let Some(exe_dir) = current_exe.parent() else {
        return Ok(InstalledAction::DownloadedFile {
            path: downloaded_path.to_path_buf(),
            needs_android_install: false,
            open_with_os: false,
        });
    };
    if !is_dir_writable(exe_dir) {
        return Ok(InstalledAction::DownloadedFile {
            path: downloaded_path.to_path_buf(),
            needs_android_install: false,
            open_with_os: false,
        });
    }

    std::fs::create_dir_all(updates_dir)?;
    let staged = updates_dir.join("staged-youtuberust");
    extract_tar_gz_entry(downloaded_path, "youtuberust", &staged)?;
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;

    if std::fs::rename(&staged, &current_exe).is_err() {
        let local_staged = exe_dir.join(format!(".youtuberust-staged-{}", std::process::id()));
        std::fs::copy(&staged, &local_staged)?;
        std::fs::set_permissions(&local_staged, std::fs::Permissions::from_mode(0o755))?;
        if let Err(err) = std::fs::rename(&local_staged, &current_exe) {
            let _ = std::fs::remove_file(&local_staged);
            let _ = std::fs::remove_file(&staged);
            return Err(err.into());
        }
        let _ = std::fs::remove_file(&staged);
    }

    let _ = std::fs::remove_file(downloaded_path);
    std::process::Command::new(&current_exe).spawn()?;
    tracing::info!(exe = %current_exe.display(), "replaced Linux binary and spawned restart");
    Ok(InstalledAction::LinuxReplacedRestart)
}

pub fn apply_downloaded_update(
    downloaded_path: &Path,
    _release: &ReleaseInfo,
    updates_dir: &Path,
) -> crate::Result<InstalledAction> {
    if !downloaded_path.is_file() {
        return Err(ServiceError::Update(format!(
            "downloaded update file does not exist: {}",
            downloaded_path.display()
        )));
    }

    #[cfg(target_os = "windows")]
    {
        apply_windows_update(downloaded_path, updates_dir)
    }

    #[cfg(target_os = "android")]
    {
        let _ = updates_dir;
        Ok(InstalledAction::DownloadedFile {
            path: downloaded_path.to_path_buf(),
            needs_android_install: true,
            open_with_os: false,
        })
    }

    #[cfg(target_os = "linux")]
    {
        apply_linux_update(downloaded_path, updates_dir)
    }

    #[cfg(target_os = "macos")]
    {
        let _ = updates_dir;
        Ok(InstalledAction::DownloadedFile {
            path: downloaded_path.to_path_buf(),
            needs_android_install: false,
            open_with_os: true,
        })
    }

    #[cfg(not(any(
        target_os = "windows",
        target_os = "android",
        target_os = "linux",
        target_os = "macos"
    )))]
    {
        let _ = updates_dir;
        Ok(InstalledAction::DownloadedFile {
            path: downloaded_path.to_path_buf(),
            needs_android_install: false,
            open_with_os: false,
        })
    }
}

fn extract_archive_version(filename: &str) -> Option<&str> {
    let rest = filename.strip_prefix("YouTubeRust-")?;
    if !rest.starts_with(['v', 'V']) {
        return None;
    }
    let stem = [".tar.gz", ".apk", ".dmg", ".deb", ".zip"]
        .iter()
        .find_map(|ext| rest.strip_suffix(ext))?;
    for marker in ["-windows-", "-linux-", "-macos-", "-android-", "-ios-"] {
        if let Some((ver, _)) = stem.split_once(marker)
            && parse_semver(ver).is_some()
        {
            return Some(ver);
        }
    }
    let first = stem.split('-').next()?;
    parse_semver(first).map(|_| first)
}

fn cleanup_old_sidecar_backups(exe_path: &Path) {
    let old_exe = PathBuf::from(format!("{}.old", exe_path.display()));
    if old_exe.exists() {
        let _ = std::fs::remove_file(old_exe);
    }
    if let Some(exe_dir) = exe_path.parent() {
        let old_dll = exe_dir.join(format!("{WINDOWS_SIDECAR_DLL_NAME}.old"));
        if old_dll.exists() {
            let _ = std::fs::remove_file(old_dll);
        }
    }
}

fn cleanup_old_update_files_in(
    updates_dir: &Path,
    current_version: &str,
    exe_path: Option<&Path>,
) {
    if let Ok(entries) = std::fs::read_dir(updates_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            let is_stale_archive = extract_archive_version(&s)
                .is_some_and(|ver| !is_newer_version(current_version, ver));
            if s.ends_with(".part")
                || s == "apply_update.cmd"
                || s.starts_with("staged-")
                || s.ends_with(".tmp")
                || is_stale_archive
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    if let Some(exe) = exe_path {
        cleanup_old_sidecar_backups(exe);
    }
}

pub fn cleanup_old_update_files(updates_dir: &Path) {
    #[cfg(target_os = "windows")]
    let exe_path = std::env::current_exe().ok();
    #[cfg(not(target_os = "windows"))]
    let exe_path: Option<PathBuf> = None;

    cleanup_old_update_files_in(updates_dir, CURRENT_VERSION, exe_path.as_deref());
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::{DeflateEncoder, GzEncoder};

    fn temp_test_dir(label: &str) -> PathBuf {
        let seq = TEMP_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "yt_services_updater_test_{label}_{}_{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn build_synthetic_zip(entries: &[(&str, &[u8], u16, Option<u32>)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central_dir = Vec::new();

        for &(name, data, method, override_crc) in entries {
            let mut hasher = Crc32Hasher::new();
            hasher.update(data);
            let crc = override_crc.unwrap_or_else(|| hasher.finalize());

            let compressed = match method {
                ZIP_METHOD_STORED => data.to_vec(),
                ZIP_METHOD_DEFLATE => {
                    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                    enc.write_all(data).unwrap();
                    enc.finish().unwrap()
                }
                other => panic!("unsupported test zip method {other}"),
            };

            let local_offset = out.len() as u32;
            let name_bytes = name.as_bytes();

            // Local file header with data descriptor flag (0x0008) to verify CD metadata is used
            out.extend_from_slice(&ZIP_LOCAL_HEADER_SIG.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0x0008u16.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&compressed);

            // Central directory header
            central_dir.extend_from_slice(&ZIP_CENTRAL_HEADER_SIG.to_le_bytes());
            central_dir.extend_from_slice(&20u16.to_le_bytes());
            central_dir.extend_from_slice(&20u16.to_le_bytes());
            central_dir.extend_from_slice(&0x0008u16.to_le_bytes());
            central_dir.extend_from_slice(&method.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&crc.to_le_bytes());
            central_dir.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
            central_dir.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central_dir.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u32.to_le_bytes());
            central_dir.extend_from_slice(&local_offset.to_le_bytes());
            central_dir.extend_from_slice(name_bytes);
        }

        let cd_offset = out.len() as u32;
        let cd_size = central_dir.len() as u32;
        out.extend_from_slice(&central_dir);

        out.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn write_octal_field(dst: &mut [u8], val: u64) {
        let width = dst.len();
        let s = format!("{val:0width$o}", width = width - 1);
        let bytes = s.as_bytes();
        let copy_len = bytes.len().min(width - 1);
        dst[..copy_len].copy_from_slice(&bytes[..copy_len]);
        dst[width - 1] = 0;
    }

    fn build_synthetic_tar_gz(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
        let mut tar_data = Vec::new();
        for &(name, typeflag, data) in entries {
            let mut header = [0u8; 512];
            let (prefix, short_name) = if let Some((p, n)) = name.rsplit_once('/') {
                if name.len() > 100 && p.len() <= 155 && n.len() <= 100 {
                    (Some(p), n)
                } else {
                    (None, name)
                }
            } else {
                (None, name)
            };

            let name_bytes = short_name.as_bytes();
            header[..name_bytes.len()].copy_from_slice(name_bytes);
            write_octal_field(&mut header[100..108], 0o755);
            write_octal_field(&mut header[108..116], 0);
            write_octal_field(&mut header[116..124], 0);
            write_octal_field(&mut header[124..136], data.len() as u64);
            write_octal_field(&mut header[136..148], 1_700_000_000);
            header[148..156].fill(b' ');
            header[156] = typeflag;
            header[257..263].copy_from_slice(b"ustar\0");
            header[263..265].copy_from_slice(b"00");
            if let Some(p) = prefix {
                let pb = p.as_bytes();
                header[345..345 + pb.len()].copy_from_slice(pb);
            }

            let sum: u64 = header.iter().map(|&b| b as u64).sum();
            let sum_str = format!("{sum:06o}\0 ");
            header[148..156].copy_from_slice(sum_str.as_bytes());

            tar_data.extend_from_slice(&header);
            tar_data.extend_from_slice(data);
            let pad = tar_padding_bytes(data.len() as u64) as usize;
            tar_data.resize(tar_data.len() + pad, 0);
        }
        tar_data.resize(tar_data.len() + 1024, 0);

        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&tar_data).unwrap();
        gz.finish().unwrap()
    }

    #[test]
    fn semver_comparison_covers_upgrades_downgrades_and_prereleases() {
        assert!(is_newer_version("0.1.7", "v0.1.8"));
        assert!(is_newer_version("0.1.9", "v0.1.10"));
        assert!(is_newer_version("0.1.7", "V0.2.0"));
        assert!(is_newer_version("0.1.7", "1.0.0"));

        assert!(!is_newer_version("0.1.7", "0.1.7"));
        assert!(!is_newer_version("0.1.7", "v0.1.7+build.42"));
        assert!(!is_newer_version("0.1.8", "v0.1.7"));
        assert!(!is_newer_version("0.2.0", "0.1.99"));

        assert!(is_newer_version("0.1.8-rc.1", "0.1.8"));
        assert!(!is_newer_version("0.1.8", "0.1.8-rc.1"));
        assert!(is_newer_version("0.1.8-alpha.2", "0.1.8-alpha.10"));
        assert!(is_newer_version("0.1.8-1", "0.1.8-alpha"));
        assert!(is_newer_version("0.1.8-alpha", "0.1.8-alpha.1"));
        assert!(!is_newer_version("0.1.8-beta", "0.1.8-alpha"));

        assert!(!is_newer_version("0.1.7", "not-a-version"));
        assert!(!is_newer_version("bad", "0.1.8"));
        assert_eq!(
            parse_semver("v1.2.3-rc.1+sha.abc"),
            Some((1, 2, 3, Some("rc.1".into())))
        );
    }

    #[test]
    fn sha256sums_parser_handles_standard_binary_and_malformed_lines() {
        let h1 = "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789";
        let h2 = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
        let content = format!(
            "\n\
             # comment line\n\
             {h1}  YouTubeRust-v0.1.8-windows-x86_64.zip\r\n\
             {h2} *./YouTubeRust-v0.1.8-linux-x86_64.tar.gz\n\
             tooshort  ignored.bin\n\
             {h1}zzzz  not_64_hex.bin\n\
             {h1}   \n"
        );

        let sums = parse_sha256sums(&content);
        assert_eq!(sums.len(), 2);
        assert_eq!(
            sums.get("YouTubeRust-v0.1.8-windows-x86_64.zip")
                .map(String::as_str),
            Some("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789")
        );
        assert_eq!(
            sums.get("YouTubeRust-v0.1.8-linux-x86_64.tar.gz")
                .map(String::as_str),
            Some(h2)
        );
    }

    #[test]
    fn expected_asset_names_match_release_workflow() {
        assert_eq!(
            UpdateTarget::WindowsX86_64.expected_asset_name("v0.1.8").as_deref(),
            Some("YouTubeRust-v0.1.8-windows-x86_64.zip")
        );
        assert_eq!(
            UpdateTarget::LinuxX86_64.expected_asset_name("v0.1.8").as_deref(),
            Some("YouTubeRust-v0.1.8-linux-x86_64.tar.gz")
        );
        assert_eq!(
            UpdateTarget::MacOsArm64.expected_asset_name("v0.1.8").as_deref(),
            Some("YouTubeRust-v0.1.8-macos-arm64.dmg")
        );
        assert_eq!(
            UpdateTarget::MacOsX86_64.expected_asset_name("v0.1.8").as_deref(),
            Some("YouTubeRust-v0.1.8-macos-x86_64.dmg")
        );
        assert_eq!(
            UpdateTarget::AndroidArm64.expected_asset_name("v0.1.8").as_deref(),
            Some("YouTubeRust-v0.1.8-android-arm64.apk")
        );
        assert_eq!(
            UpdateTarget::IosArm64.expected_asset_name("v0.1.8").as_deref(),
            Some("YouTubeRust-v0.1.8-ios-arm64.ipa")
        );
        assert_eq!(UpdateTarget::Other.expected_asset_name("v0.1.8"), None);
    }

    #[test]
    fn extract_zip_entry_supports_stored_deflate_and_detects_bad_crc() {
        let dir = temp_test_dir("zip");
        let stored_payload = b"LICENSE MIT YouTubeRust";
        let deflate_payload = b"MZ\x90\x00fake-pe-header-repeated-repeated-repeated-payload-1234567890";

        let zip_bytes = build_synthetic_zip(&[
            ("dist\\LICENSE.txt", stored_payload, ZIP_METHOD_STORED, None),
            ("dist/YouTubeRust.exe", deflate_payload, ZIP_METHOD_DEFLATE, None),
        ]);
        let zip_path = dir.join("release.zip");
        std::fs::write(&zip_path, zip_bytes).unwrap();

        let out_license = dir.join("LICENSE.txt");
        extract_zip_entry(&zip_path, "LICENSE.txt", &out_license).unwrap();
        assert_eq!(std::fs::read(&out_license).unwrap(), stored_payload);

        let out_exe = dir.join("YouTubeRust.exe");
        extract_zip_entry(&zip_path, "YouTubeRust.exe", &out_exe).unwrap();
        assert_eq!(std::fs::read(&out_exe).unwrap(), deflate_payload);

        // Corrupt CRC-32 must fail cleanly without leaving destination
        let bad_zip_bytes = build_synthetic_zip(&[(
            "YouTubeRust.exe",
            deflate_payload,
            ZIP_METHOD_DEFLATE,
            Some(0xDEAD_BEEF),
        )]);
        let bad_zip_path = dir.join("bad_crc.zip");
        std::fs::write(&bad_zip_path, bad_zip_bytes).unwrap();
        let bad_out = dir.join("should_not_exist.exe");
        assert!(extract_zip_entry(&bad_zip_path, "YouTubeRust.exe", &bad_out).is_err());
        assert!(!bad_out.exists());

        // Path traversal in ZIP must be rejected
        let traversal_zip_bytes =
            build_synthetic_zip(&[("../YouTubeRust.exe", deflate_payload, ZIP_METHOD_STORED, None)]);
        let traversal_zip_path = dir.join("traversal.zip");
        std::fs::write(&traversal_zip_path, traversal_zip_bytes).unwrap();
        assert!(extract_zip_entry(&traversal_zip_path, "YouTubeRust.exe", &bad_out).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_optional_zip_entry_handles_present_absent_and_corrupt_sidecar_dll() {
        let dir = temp_test_dir("zip_optional_dll");
        let exe_payload = b"MZ\x90\x00youtube-rust-exe-payload";
        let dll_payload = b"MZ\x90\x00libmpv-2-dll-payload-repeated-repeated-1234567890";

        let zip_with_dll_bytes = build_synthetic_zip(&[
            ("dist/YouTubeRust.exe", exe_payload, ZIP_METHOD_DEFLATE, None),
            ("dist/libmpv-2.dll", dll_payload, ZIP_METHOD_DEFLATE, None),
        ]);
        let zip_with_dll = dir.join("with_dll.zip");
        std::fs::write(&zip_with_dll, zip_with_dll_bytes).unwrap();

        let staged_dll = dir.join("staged-libmpv-2.dll");
        let extracted =
            extract_optional_zip_entry(&zip_with_dll, WINDOWS_SIDECAR_DLL_NAME, &staged_dll)
                .unwrap();
        assert_eq!(extracted.as_deref(), Some(staged_dll.as_path()));
        assert_eq!(std::fs::read(&staged_dll).unwrap(), dll_payload);

        let zip_without_dll_bytes = build_synthetic_zip(&[
            ("YouTubeRust.exe", exe_payload, ZIP_METHOD_STORED, None),
            ("LICENSE.txt", b"MIT", ZIP_METHOD_STORED, None),
        ]);
        let zip_without_dll = dir.join("without_dll.zip");
        std::fs::write(&zip_without_dll, zip_without_dll_bytes).unwrap();

        let missing_dest = dir.join("absent-libmpv-2.dll");
        let absent =
            extract_optional_zip_entry(&zip_without_dll, WINDOWS_SIDECAR_DLL_NAME, &missing_dest)
                .unwrap();
        assert_eq!(absent, None);
        assert!(!missing_dest.exists());

        let corrupt_dll_zip_bytes = build_synthetic_zip(&[(
            "libmpv-2.dll",
            dll_payload,
            ZIP_METHOD_DEFLATE,
            Some(0xBAD0_C0DE),
        )]);
        let corrupt_dll_zip = dir.join("corrupt_dll.zip");
        std::fs::write(&corrupt_dll_zip, corrupt_dll_zip_bytes).unwrap();
        let corrupt_dest = dir.join("corrupt-libmpv-2.dll");
        assert!(extract_optional_zip_entry(
            &corrupt_dll_zip,
            WINDOWS_SIDECAR_DLL_NAME,
            &corrupt_dest
        )
        .is_err());
        assert!(!corrupt_dest.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_tar_gz_entry_extracts_matching_regular_file_and_skips_others() {
        let dir = temp_test_dir("targz");
        let bin_payload = b"\x7fELF-linux-binary-contents-0123456789abcdef";
        let desktop_payload = b"[Desktop Entry]\nName=YouTubeRust\n";
        let long_prefix_path = format!("{}/youtuberust", "a".repeat(80));

        let tar_gz_bytes = build_synthetic_tar_gz(&[
            ("./", b'5', b""),
            ("youtuberust.desktop", b'0', desktop_payload),
            (&long_prefix_path, b'0', bin_payload),
        ]);
        let archive_path = dir.join("release.tar.gz");
        std::fs::write(&archive_path, tar_gz_bytes).unwrap();

        let out_bin = dir.join("staged-youtuberust");
        extract_tar_gz_entry(&archive_path, "youtuberust", &out_bin).unwrap();
        assert_eq!(std::fs::read(&out_bin).unwrap(), bin_payload);

        let out_missing = dir.join("missing");
        assert!(extract_tar_gz_entry(&archive_path, "nonexistent", &out_missing).is_err());
        assert!(!out_missing.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn github_release_parsing_filters_draft_prerelease_and_picks_linux_fallback() {
        let draft = GitHubRelease {
            tag_name: "v0.2.0".into(),
            name: None,
            body: None,
            html_url: None,
            published_at: None,
            draft: true,
            prerelease: false,
            assets: vec![],
        };
        assert!(matches!(
            parse_github_release_outcome(draft, UpdateTarget::WindowsX86_64, "0.1.7").unwrap(),
            UpdateCheckOutcome::UpToDate { .. }
        ));

        let release = GitHubRelease {
            tag_name: "v0.1.8".into(),
            name: Some("YouTubeRust v0.1.8".into()),
            body: Some("Bug fixes".into()),
            html_url: Some("https://github.com/PhamTriHien/YouTubeRust/releases/tag/v0.1.8".into()),
            published_at: Some("2026-12-01T00:00:00Z".into()),
            draft: false,
            prerelease: false,
            assets: vec![
                GitHubAsset {
                    name: "YouTubeRust-v0.1.8-linux-x86_64.deb".into(),
                    browser_download_url: "https://example.com/app.deb".into(),
                    size: 1234,
                },
                GitHubAsset {
                    name: "SHA256SUMS.txt".into(),
                    browser_download_url: "https://example.com/SHA256SUMS.txt".into(),
                    size: 128,
                },
            ],
        };
        let outcome =
            parse_github_release_outcome(release, UpdateTarget::LinuxX86_64, "0.1.7").unwrap();
        match outcome {
            UpdateCheckOutcome::UpdateAvailable(info) => {
                assert_eq!(info.version, "0.1.8");
                assert_eq!(
                    info.asset_name.as_deref(),
                    Some("YouTubeRust-v0.1.8-linux-x86_64.deb")
                );
                assert_eq!(
                    info.checksums_url.as_deref(),
                    Some("https://example.com/SHA256SUMS.txt")
                );
            }
            other => panic!("expected UpdateAvailable, got {other:?}"),
        }
    }

    #[test]
    fn cleanup_removes_only_update_artifacts() {
        let dir = temp_test_dir("cleanup");
        let install_dir = dir.join("install");
        let updates_dir = dir.join("updates");
        std::fs::create_dir_all(&install_dir).unwrap();
        std::fs::create_dir_all(&updates_dir).unwrap();

        let part = updates_dir.join("YouTubeRust.zip.part");
        let cmd = updates_dir.join("apply_update.cmd");
        let staged_exe = updates_dir.join("staged-YouTubeRust.exe");
        let staged_dll = updates_dir.join("staged-libmpv-2.dll");
        let old_zip = updates_dir.join("YouTubeRust-v0.1.8-windows-x86_64.zip");
        let cur_apk = updates_dir.join("YouTubeRust-v0.1.17-android-arm64.apk");
        let newer_zip = updates_dir.join("YouTubeRust-v99.0.0-windows-x86_64.zip");
        let unrelated = updates_dir.join("notes.txt");

        let active_exe = install_dir.join("YouTubeRust.exe");
        let old_exe = install_dir.join("YouTubeRust.exe.old");
        let active_dll = install_dir.join("libmpv-2.dll");
        let old_dll = install_dir.join("libmpv-2.dll.old");

        std::fs::write(&part, b"partial").unwrap();
        std::fs::write(&cmd, b"@echo off").unwrap();
        std::fs::write(&staged_exe, b"exe").unwrap();
        std::fs::write(&staged_dll, b"dll").unwrap();
        std::fs::write(&old_zip, b"old").unwrap();
        std::fs::write(&cur_apk, b"cur").unwrap();
        std::fs::write(&newer_zip, b"new").unwrap();
        std::fs::write(&unrelated, b"keep").unwrap();
        std::fs::write(&active_exe, b"running-exe").unwrap();
        std::fs::write(&old_exe, b"old-exe").unwrap();
        std::fs::write(&active_dll, b"running-dll").unwrap();
        std::fs::write(&old_dll, b"old-dll").unwrap();

        cleanup_old_update_files_in(&updates_dir, "0.1.17", Some(&active_exe));
        assert!(!part.exists());
        assert!(!cmd.exists());
        assert!(!staged_exe.exists());
        assert!(!staged_dll.exists());
        assert!(!old_zip.exists());
        assert!(!cur_apk.exists());
        assert!(newer_zip.exists());
        assert!(unrelated.exists());
        assert!(active_exe.exists());
        assert!(!old_exe.exists());
        assert!(active_dll.exists());
        assert!(!old_dll.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn serve_once_responses(
        routes: HashMap<String, (u16, Vec<u8>)>,
        expected_requests: usize,
    ) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let routes = std::sync::Arc::new(routes);

        tokio::spawn(async move {
            for _ in 0..expected_requests {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut req_buf = [0u8; 4096];
                    let n = sock.read(&mut req_buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&req_buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (status, body) = routes
                        .get(path)
                        .cloned()
                        .unwrap_or_else(|| (404, b"not found".to_vec()));
                    let header = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        format!("http://{addr}")
    }

    #[tokio::test]
    async fn download_and_verify_update_verifies_sha256_and_cleans_up_on_mismatch() {
        let dir = temp_test_dir("download");
        let payload = vec![b'Y'; 150_000];
        let digest = encode_hex_lower(&Sha256::digest(&payload));
        let asset_name = "YouTubeRust-v0.1.8-windows-x86_64.zip";

        let mut routes = HashMap::new();
        routes.insert(format!("/{asset_name}"), (200, payload.clone()));
        routes.insert(
            "/SHA256SUMS.txt".to_string(),
            (200, format!("{digest}  {asset_name}\n").into_bytes()),
        );
        routes.insert(
            "/BADSUMS.txt".to_string(),
            (
                200,
                format!(
                    "{}  {asset_name}\n",
                    "0".repeat(64)
                )
                .into_bytes(),
            ),
        );

        let base_url = serve_once_responses(routes, 4).await;
        let client = ServicesClient::new(reqwest::Client::new());

        let good_release = ReleaseInfo {
            tag_name: "v0.1.8".into(),
            version: "0.1.8".into(),
            name: "YouTubeRust v0.1.8".into(),
            body: String::new(),
            html_url: RELEASES_PAGE_URL.into(),
            published_at: None,
            asset_name: Some(asset_name.into()),
            asset_url: Some(format!("{base_url}/{asset_name}")),
            asset_size: Some(payload.len() as u64),
            checksums_url: Some(format!("{base_url}/SHA256SUMS.txt")),
        };

        let mut stages = Vec::new();
        let downloaded = client
            .download_and_verify_update(&good_release, &dir, |p| stages.push(p))
            .await
            .unwrap();
        assert_eq!(downloaded, dir.join(asset_name));
        assert_eq!(std::fs::read(&downloaded).unwrap(), payload);
        assert!(!dir.join(format!("{asset_name}.part")).exists());
        assert!(stages.iter().any(|p| p.stage == UpdateStage::Downloading));
        assert_eq!(stages.last().map(|p| p.stage), Some(UpdateStage::Verifying));

        let bad_release = ReleaseInfo {
            checksums_url: Some(format!("{base_url}/BADSUMS.txt")),
            ..good_release
        };
        let bad_dir = temp_test_dir("download_bad");
        let err = client
            .download_and_verify_update(&bad_release, &bad_dir, |_| {})
            .await
            .unwrap_err();
        assert!(matches!(err, ServiceError::Update(_)));
        assert!(!bad_dir.join(format!("{asset_name}.part")).exists());
        assert!(!bad_dir.join(asset_name).exists());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&bad_dir);
    }

    #[tokio::test]
    async fn download_rejects_missing_checksums_and_reuses_cached_verified_file() {
        let dir = temp_test_dir("cached_reuse");
        let payload = vec![b'Z'; 4096];
        let digest = encode_hex_lower(&Sha256::digest(&payload));
        let asset_name = "YouTubeRust-v99.0.0-windows-x86_64.zip";
        let final_path = dir.join(asset_name);
        std::fs::write(&final_path, &payload).unwrap();

        let client = ServicesClient::new(reqwest::Client::new());
        let missing_cs_release = ReleaseInfo {
            tag_name: "v99.0.0".into(),
            version: "99.0.0".into(),
            name: "YouTubeRust v99.0.0".into(),
            body: String::new(),
            html_url: RELEASES_PAGE_URL.into(),
            published_at: None,
            asset_name: Some(asset_name.into()),
            asset_url: Some("http://127.0.0.1:9/unreachable.zip".into()),
            asset_size: Some(payload.len() as u64),
            checksums_url: None,
        };
        let err = client
            .download_and_verify_update(&missing_cs_release, &dir, |_| {})
            .await
            .unwrap_err();
        assert!(matches!(err, ServiceError::Update(ref m) if m.contains("SHA256SUMS.txt")));

        let mut routes = HashMap::new();
        routes.insert(
            "/SHA256SUMS.txt".to_string(),
            (200, format!("{digest}  {asset_name}\n").into_bytes()),
        );
        let base_url = serve_once_responses(routes, 1).await;
        let cached_release = ReleaseInfo {
            checksums_url: Some(format!("{base_url}/SHA256SUMS.txt")),
            ..missing_cs_release
        };
        let mut stages = Vec::new();
        let out = client
            .download_and_verify_update(&cached_release, &dir, |p| stages.push(p))
            .await
            .unwrap();
        assert_eq!(out, final_path);
        assert!(stages.iter().all(|p| p.stage == UpdateStage::Verifying));
        assert_eq!(stages.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn check_for_update_uses_etag_cache_and_parses_rate_limits() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body = serde_json::json!({
            "tag_name": "v99.0.0",
            "name": "YouTubeRust v99.0.0",
            "body": "Notes",
            "html_url": "https://github.com/PhamTriHien/YouTubeRust/releases/tag/v99.0.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "YouTubeRust-v99.0.0-windows-x86_64.zip",
                    "browser_download_url": "https://example.com/app.zip",
                    "size": 1024
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://example.com/SHA256SUMS.txt",
                    "size": 128
                }
            ]
        })
        .to_string();

        let srv = tokio::spawn(async move {
            for step in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = match step {
                    0 => format!(
                        "HTTP/1.1 200 OK\r\nETag: W/\"rel-99\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    ),
                    1 => {
                        assert!(req.to_ascii_lowercase().contains("if-none-match: w/\"rel-99\""));
                        "HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    }
                    _ => "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 120\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let client = ServicesClient::new(reqwest::Client::new());
        let cache = Mutex::new(None);
        let url = format!("http://{addr}/releases/latest");
        let first = client
            .check_for_update_at(&url, UpdateTarget::WindowsX86_64, "0.1.17", &cache)
            .await
            .unwrap();
        let second = client
            .check_for_update_at(&url, UpdateTarget::WindowsX86_64, "0.1.17", &cache)
            .await
            .unwrap();
        assert_eq!(first, second);
        assert!(matches!(first, UpdateCheckOutcome::UpdateAvailable(_)));

        let err = client
            .check_for_update_at(&url, UpdateTarget::WindowsX86_64, "0.1.17", &cache)
            .await
            .unwrap_err();
        assert!(matches!(err, ServiceError::Update(ref m) if m.contains("rate limit") && m.contains("2m")));
        srv.await.unwrap();
    }

    #[test]
    fn windows_swap_script_escapes_percent_inside_body_and_relaunches_on_rollback() {
        let target = Path::new(r"C:\Users\100%User\YouTubeRust.exe");
        let staged = Path::new(r"C:\Users\100%User\updates\staged-YouTubeRust.exe");
        let archive = Path::new(r"C:\Users\100%User\updates\YouTubeRust-v0.1.18-windows-x86_64.zip");
        let script = build_windows_swap_script(target, staged, None, archive).unwrap();
        assert!(script.contains(r#"set "TARGET=C:\Users\100%%User\YouTubeRust.exe""#));
        assert!(script.contains(r#"set "BACKUP=C:\Users\100%%User\YouTubeRust.exe.old""#));
        assert!(!script.contains("DLL_TARGET"));
        assert!(!script.contains("libmpv-2.dll"));
        assert!(script.contains("if errorlevel 1 goto :rollback"));
        assert!(script.contains(":rollback\r\n"));
        assert!(script.contains("if exist \"%TARGET%\" start \"\" \"%TARGET%\""));
        assert_eq!(
            validate_cmd_arg_path(Path::new(r"C:\Users\100%User\apply_update.cmd")).unwrap(),
            r"C:\Users\100%User\apply_update.cmd"
        );
    }

    #[test]
    fn windows_swap_script_swaps_and_rolls_back_sidecar_dll_when_present() {
        let target = Path::new(r"C:\Users\100%User\YouTubeRust.exe");
        let staged = Path::new(r"C:\Users\100%User\updates\staged-YouTubeRust.exe");
        let target_dll = Path::new(r"C:\Users\100%User\libmpv-2.dll");
        let staged_dll = Path::new(r"C:\Users\100%User\updates\staged-libmpv-2.dll");
        let archive = Path::new(r"C:\Users\100%User\updates\YouTubeRust-v0.1.18-windows-x86_64.zip");

        let script =
            build_windows_swap_script(target, staged, Some((target_dll, staged_dll)), archive)
                .unwrap();

        assert!(script.contains(r#"set "TARGET=C:\Users\100%%User\YouTubeRust.exe""#));
        assert!(script.contains(r#"set "BACKUP=C:\Users\100%%User\YouTubeRust.exe.old""#));
        assert!(script.contains(r#"set "DLL_TARGET=C:\Users\100%%User\libmpv-2.dll""#));
        assert!(script.contains(r#"set "DLL_BACKUP=C:\Users\100%%User\libmpv-2.dll.old""#));
        assert!(script.contains(r#"set "DLL_STAGED=C:\Users\100%%User\updates\staged-libmpv-2.dll""#));
        assert!(script.contains("if not exist \"%STAGED%\" exit /b 1\r\n"));
        assert!(script.contains("if not exist \"%DLL_STAGED%\" exit /b 1\r\n"));
        assert!(script.contains("if not exist \"%DLL_TARGET%\" goto :moved_old_dll\r\n"));
        assert!(script.contains("move /Y \"%DLL_TARGET%\" \"%DLL_BACKUP%\" >nul 2>&1\r\n"));
        assert!(script.contains(":moved_old_dll\r\n"));
        assert!(script.contains("move /Y \"%STAGED%\" \"%TARGET%\" >nul 2>&1\r\nif errorlevel 1 goto :rollback\r\n"));
        assert!(script.contains("move /Y \"%DLL_STAGED%\" \"%DLL_TARGET%\" >nul 2>&1\r\nif errorlevel 1 goto :rollback\r\n"));
        assert!(script.contains("if exist \"%DLL_BACKUP%\" del /F /Q \"%DLL_BACKUP%\" >nul 2>&1\r\n"));
        assert!(script.contains(":rollback\r\n"));
        assert!(script.contains("if \"%EXE_BACKED_UP%\"==\"1\" if exist \"%BACKUP%\" move /Y \"%BACKUP%\" \"%TARGET%\" >nul 2>&1\r\n"));
        assert!(script.contains("if \"%DLL_BACKED_UP%\"==\"1\" if exist \"%DLL_BACKUP%\" move /Y \"%DLL_BACKUP%\" \"%DLL_TARGET%\" >nul 2>&1\r\n"));
        assert!(script.contains("if \"%DLL_STAGE_REACHED%\"==\"1\" if \"%DLL_BACKED_UP%\"==\"0\" if exist \"%DLL_TARGET%\" del /F /Q \"%DLL_TARGET%\" >nul 2>&1\r\n"));
        assert!(script.contains("if exist \"%TARGET%\" start \"\" \"%TARGET%\"\r\n"));

        let bad_dll = Path::new("C:\\Users\\bad\"quote\\libmpv-2.dll");
        assert!(build_windows_swap_script(target, staged, Some((bad_dll, staged_dll)), archive).is_err());
    }
}
