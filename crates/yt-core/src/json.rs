use serde_json::Value;

pub fn text(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    if let Some(s) = v.get("simpleText").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(runs) = v.get("runs").and_then(Value::as_array) {
        return runs
            .iter()
            .filter_map(|r| r.get("text").and_then(Value::as_str))
            .collect::<String>();
    }
    if let Some(s) = v.get("content").and_then(Value::as_str) {
        return s.to_string();
    }
    String::new()
}

pub fn opt_text(v: Option<&Value>) -> Option<String> {
    v.map(text).filter(|s| !s.is_empty())
}

pub fn s(v: &Value, ptr: &str) -> Option<String> {
    v.pointer(ptr).and_then(Value::as_str).map(str::to_string)
}

pub fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => {
            if let Some(x) = m.get(key) {
                return Some(x);
            }
            m.values().find_map(|c| find(c, key))
        }
        Value::Array(a) => a.iter().find_map(|c| find(c, key)),
        _ => None,
    }
}

pub fn find_all<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(m) => {
            for (k, c) in m {
                if k == key {
                    out.push(c);
                } else {
                    find_all(c, key, out);
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|c| find_all(c, key, out)),
        _ => {}
    }
}

pub fn is_valid_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn is_promo_or_non_watch_command(val: &Value) -> bool {
    if has_valid_watch_endpoint(val) {
        return false;
    }
    contains_promo_command(val)
}

fn has_valid_watch_endpoint(val: &Value) -> bool {
    match val {
        Value::Object(m) => m.iter().any(|(k, c)| {
            ((k == "watchEndpoint" || k == "reelWatchEndpoint")
                && c.get("videoId")
                    .and_then(Value::as_str)
                    .is_some_and(is_valid_video_id))
                || has_valid_watch_endpoint(c)
        }),
        Value::Array(a) => a.iter().any(has_valid_watch_endpoint),
        _ => false,
    }
}

pub const PROMO_BROWSE_PREFIXES: &[&str] = &[
    "SPunlimited",
    "FEunlimited",
    "SPmembership",
    "FEstorefront",
    "FEpremium",
    "SPyoutube_premium",
    "FEcommerce",
];

pub fn is_promo_browse_id(id: &str) -> bool {
    let trimmed = id.trim();
    PROMO_BROWSE_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
}

pub fn contains_promo_command(val: &Value) -> bool {
    const PROMO_KEYS: &[&str] = &[
        "urlEndpoint",
        "ypcGetOffersEndpoint",
        "ypcGetCartEndpoint",
        "showDialogCommand",
        "openPopupAction",
    ];
    match val {
        Value::Object(m) => m.iter().any(|(k, c)| {
            PROMO_KEYS.contains(&k.as_str())
                || (k == "browseEndpoint"
                    && c.get("browseId")
                        .and_then(Value::as_str)
                        .is_some_and(is_promo_browse_id))
                || contains_promo_command(c)
        }),
        Value::Array(a) => a.iter().any(contains_promo_command),
        _ => false,
    }
}

pub const AD_RENDERERS: &[&str] = &[
    "adSlotRenderer",
    "inFeedAdLayoutRenderer",
    "adSlotAndLayoutMetadata",
    "promotedVideoRenderer",
    "compactPromotedVideoRenderer",
    "promotedSparklesWebRenderer",
    "promotedSparklesTextSearchRenderer",
    "promotedSparklesTextCtRenderer",
    "searchPyvRenderer",
    "bannerPromoRenderer",
    "statementBannerRenderer",
    "mealbarPromoRenderer",
    "compactPromotedItemRenderer",
    "backgroundPromoRenderer",
    "defaultPromoPanelRenderer",
    "upsellDialogRenderer",
    "feedNudgeRenderer",
    "guideSigninPromoRenderer",
    "adsEngagementPanelContentRenderer",
    "brandVideoShelfRenderer",
    "brandVideoSingletonRenderer",
    "videoMastheadAdV3Renderer",
    "mastheadAdV4Renderer",
    "primetimePromoRenderer",
    "playerLegacyDesktopWatchAdsRenderer",
    "playerLegacyDesktopYpcOfferRenderer",
    "playerLegacyDesktopYpcTrailerRenderer",
    "ypcTrailerRenderer",
    "offerModuleRenderer",
    "inlineSurveyRenderer",
    "checkboxSurveyRenderer",
    "singleOptionSurveyRenderer",
    "merchandiseShelfRenderer",
    "productListRenderer",
    "ticketShelfRenderer",
    "adBreakServiceRenderer",
    "displayAdRenderer",
    "actionCompanionAdRenderer",
    "feedAdMetadataViewModel",
    "miniGameCardViewModel",
    "genAiFeedbackFormViewModel",
    "singleActionEmergencySupportRenderer",
    "fullWidthPortraitAdLayoutRenderer",
    "clarificationRenderer",
    "emergencyOneboxRenderer",
    "infoPanelContainerRenderer",
    "infoPanelContentRenderer",
];

pub const AD_MARKERS: &[&str] = &[
    "adSlotLoggingData",
    "adLayoutLoggingData",
    "adClientParams",
    "adVideoId",
    "promotedVideoRenderer",
    "promoConfig",
    "promoId",
    "ypcGetOffersEndpoint",
    "ypcGetCartEndpoint",
    "adInfoRenderer",
];

pub fn is_ad_renderer(key: &str) -> bool {
    matches!(
        key,
        "adSlotRenderer"
            | "inFeedAdLayoutRenderer"
            | "adSlotAndLayoutMetadata"
            | "promotedVideoRenderer"
            | "compactPromotedVideoRenderer"
            | "promotedSparklesWebRenderer"
            | "promotedSparklesTextSearchRenderer"
            | "promotedSparklesTextCtRenderer"
            | "searchPyvRenderer"
            | "bannerPromoRenderer"
            | "statementBannerRenderer"
            | "mealbarPromoRenderer"
            | "compactPromotedItemRenderer"
            | "backgroundPromoRenderer"
            | "defaultPromoPanelRenderer"
            | "upsellDialogRenderer"
            | "feedNudgeRenderer"
            | "guideSigninPromoRenderer"
            | "adsEngagementPanelContentRenderer"
            | "brandVideoShelfRenderer"
            | "brandVideoSingletonRenderer"
            | "videoMastheadAdV3Renderer"
            | "mastheadAdV4Renderer"
            | "primetimePromoRenderer"
            | "playerLegacyDesktopWatchAdsRenderer"
            | "playerLegacyDesktopYpcOfferRenderer"
            | "playerLegacyDesktopYpcTrailerRenderer"
            | "ypcTrailerRenderer"
            | "offerModuleRenderer"
            | "inlineSurveyRenderer"
            | "checkboxSurveyRenderer"
            | "singleOptionSurveyRenderer"
            | "merchandiseShelfRenderer"
            | "productListRenderer"
            | "ticketShelfRenderer"
            | "adBreakServiceRenderer"
            | "displayAdRenderer"
            | "actionCompanionAdRenderer"
            | "feedAdMetadataViewModel"
            | "miniGameCardViewModel"
            | "genAiFeedbackFormViewModel"
            | "singleActionEmergencySupportRenderer"
            | "fullWidthPortraitAdLayoutRenderer"
            | "clarificationRenderer"
            | "emergencyOneboxRenderer"
            | "infoPanelContainerRenderer"
            | "infoPanelContentRenderer"
    )
}

pub fn is_ad_marker(key: &str) -> bool {
    matches!(
        key,
        "adSlotLoggingData"
            | "adLayoutLoggingData"
            | "adClientParams"
            | "adVideoId"
            | "promotedVideoRenderer"
            | "promoConfig"
            | "promoId"
            | "ypcGetOffersEndpoint"
            | "ypcGetCartEndpoint"
            | "adInfoRenderer"
    )
}

pub fn is_ad(v: &Value) -> bool {
    match v {
        Value::Object(m) => m.iter().any(|(k, c)| {
            is_ad_marker(k)
                || is_ad_renderer(k)
                || ((k == "style" || k == "badgeStyle")
                    && matches!(
                        c.as_str(),
                        Some("BADGE_STYLE_TYPE_AD" | "BADGE_STYLE_TYPE_AD_INFO")
                    ))
                || (k == "iconType" && c.as_str() == Some("AD_BADGE"))
                || is_ad(c)
        }),
        Value::Array(a) => a.iter().any(is_ad),
        _ => false,
    }
}

pub fn best_thumb(v: &Value) -> Option<String> {
    let arr = v
        .get("thumbnails")
        .or_else(|| v.get("sources"))
        .and_then(Value::as_array)?;
    let w = |t: &&Value| t.get("width").and_then(Value::as_u64).unwrap_or(0);
    let h = |t: &&Value| t.get("height").and_then(Value::as_u64).unwrap_or(0);
    let best = arr
        .iter()
        .filter(|t| w(t) >= 600 || h(t) >= 700)
        .min_by_key(|t| w(t) * h(t).max(1))
        .or_else(|| arr.iter().max_by_key(w))?;
    best.get("url")
        .and_then(Value::as_str)
        .map(fix_url)
        .map(|u| limit_avatar(&u))
}

pub fn small_thumb(v: &Value) -> Option<String> {
    let arr = v
        .get("thumbnails")
        .or_else(|| v.get("sources"))
        .and_then(Value::as_array)?;
    arr.first()
        .and_then(|t| t.get("url"))
        .and_then(Value::as_str)
        .map(fix_url)
}

pub fn limit_avatar(u: &str) -> String {
    if !(u.contains("yt3.ggpht.com") || u.contains("yt3.googleusercontent.com")) {
        return u.to_string();
    }
    if let Some(i) = u.rfind("=s") {
        let rest = &u[i + 2..];
        let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0
            && rest[..digits]
                .parse::<u32>()
                .map(|n| n > 240)
                .unwrap_or(false)
        {
            return format!("{}=s240{}", &u[..i], &rest[digits..]);
        }
    }
    u.to_string()
}

pub fn fix_url(u: &str) -> String {
    if let Some(r) = u.strip_prefix("//") {
        format!("https://{r}")
    } else {
        u.to_string()
    }
}

pub fn parse_duration(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let mut total = 0u64;
    for part in s.split(':') {
        let n: u64 = part.trim().parse().ok()?;
        total = total * 60 + n;
    }
    Some(total)
}

pub fn format_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn parse_relative_time(s: &str) -> Option<i64> {
    relative_secs(s).map(|secs| now_unix() - secs)
}

pub(crate) fn relative_secs(s: &str) -> Option<i64> {
    let lower = s.to_lowercase();
    const COUNTS: [&str; 11] = [
        "view", "vue", "aufruf", "visualiz", "vista", "weergave", "watching", "spectat",
        "zuschau", "subscri", "abonn",
    ];
    if COUNTS.iter().any(|c| lower.contains(c)) {
        return None;
    }
    let start = lower.find(|c: char| c.is_ascii_digit())?;
    let rest = &lower[start..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let n: i64 = digits.parse().ok()?;
    let after = &rest[digits.len()..];
    if after.starts_with('.') || after.starts_with(',') {
        return None;
    }
    let attached = !after.starts_with(char::is_whitespace);
    let unit: String = after
        .trim_start()
        .chars()
        .take_while(|c| c.is_alphabetic())
        .collect();
    let u = unit.as_str();
    let p = |prefixes: &[&str]| prefixes.iter().any(|x| u.starts_with(x));
    let secs = if u.is_empty() || u == "k" {
        return None;
    } else if u == "m" {
        if attached {
            60
        } else if lower.contains("il y a") {
            30 * 86400
        } else {
            return None;
        }
    } else if p(&["mo", "mois", "mes", "monat", "maand", "mies"]) {
        30 * 86400
    } else if p(&["min"]) {
        60
    } else if p(&["sem", "settiman", "woche", "week", "wk", "w", "tydz"]) {
        7 * 86400
    } else if p(&["sec", "seg", "sek", "seconde", "secondo"]) || u == "s" {
        1
    } else if p(&["h", "heure", "stund", "ora", "ore", "uur", "godz"]) {
        3600
    } else if p(&["d", "jour", "j", "tag", "giorn", "dag", "dzie"]) {
        86400
    } else if p(&["y", "an", "añ", "jahr", "jaar", "ann", "rok", "lat"]) || u == "a" {
        365 * 86400
    } else {
        return None;
    };
    Some(n * secs)
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn relative_from_ts(ts: i64) -> String {
    let d = (now_unix() - ts).max(0);
    let (n, u) = if d < 60 {
        return "just now".into();
    } else if d < 3600 {
        (d / 60, "minute")
    } else if d < 86400 {
        (d / 3600, "hour")
    } else if d < 7 * 86400 {
        (d / 86400, "day")
    } else if d < 30 * 86400 {
        (d / (7 * 86400), "week")
    } else if d < 365 * 86400 {
        (d / (30 * 86400), "month")
    } else {
        (d / (365 * 86400), "year")
    };
    format!("{n} {u}{} ago", if n == 1 { "" } else { "s" })
}

pub fn parse_count(s: &str) -> Option<u64> {
    let t: String = s
        .trim()
        .chars()
        .filter(|c| *c != ',' && !c.is_whitespace())
        .collect();
    let end = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(t.len());
    let num: f64 = t[..end].parse().ok()?;
    let mult = match t[end..].chars().next().map(|c| c.to_ascii_uppercase()) {
        Some('K') => 1e3,
        Some('M') => 1e6,
        Some('B') => 1e9,
        _ => 1.0,
    };
    Some((num * mult).round() as u64)
}

pub fn compact_number(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => trim_dec(n as f64 / 1e3, "K"),
        1_000_000..=999_999_999 => trim_dec(n as f64 / 1e6, "M"),
        _ => trim_dec(n as f64 / 1e9, "B"),
    }
}

fn trim_dec(v: f64, suf: &str) -> String {
    if v >= 100.0 {
        format!("{:.0}{suf}", v)
    } else {
        format!("{:.1}{suf}", v).replace(".0", "")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_size_clamped() {
        assert_eq!(
            limit_avatar("https://yt3.ggpht.com/abc=s900-c-k-c0x00ffffff-no-rj"),
            "https://yt3.ggpht.com/abc=s240-c-k-c0x00ffffff-no-rj"
        );
        assert_eq!(
            limit_avatar("https://yt3.ggpht.com/abc=s88-c-k"),
            "https://yt3.ggpht.com/abc=s88-c-k"
        );
        assert_eq!(
            limit_avatar("https://i.ytimg.com/vi/x/hq720.jpg"),
            "https://i.ytimg.com/vi/x/hq720.jpg"
        );
    }

    #[test]
    fn relative_time_languages() {
        let day = 86400;
        for (input, want) in [
            ("3 days ago", 3 * day),
            ("Streamed 2 weeks ago", 14 * day),
            ("17y", 17 * 365 * day),
            ("2mo", 60 * day),
            ("5 minutes ago", 300),
            ("il y a 3 jours", 3 * day),
            ("vor 3 Tagen", 3 * day),
            ("hace 2 días", 2 * day),
            ("3 giorni fa", 3 * day),
            ("5m", 300),
        ] {
            assert_eq!(relative_secs(input), Some(want), "{input}");
        }
        for s in ["1.2M views", "3 M de vues", "450 watching", "21\u{a0}M"] {
            assert_eq!(relative_secs(s), None, "{s}");
        }
    }

    #[test]
    fn duration_and_counts() {
        assert_eq!(parse_duration("1:02:03"), Some(3723));
        assert_eq!(format_duration(3723), "1:02:03");
        assert_eq!(parse_count("1.2M views"), Some(1_200_000));
        assert_eq!(compact_number(12_500), "12.5K");
    }

    #[test]
    fn ad_matchers_cover_constants() {
        for key in AD_RENDERERS {
            assert!(is_ad_renderer(key), "missing renderer {key}");
        }
        for key in AD_MARKERS {
            assert!(is_ad_marker(key), "missing marker {key}");
        }
        assert!(!is_ad_renderer("videoRenderer"));
        assert!(!is_ad_marker("videoId"));
    }

    #[test]
    fn promo_browse_prefixes_detect_premium_and_commerce() {
        for id in [
            "SPunlimited",
            "FEunlimited_music",
            "SPmembership",
            "FEstorefront",
            "FEpremium",
            "FEpremium_offer",
            "SPyoutube_premium",
            "FEcommerce",
        ] {
            assert!(is_promo_browse_id(id), "expected promo browse id: {id}");
            let cmd = serde_json::json!({ "browseEndpoint": { "browseId": id } });
            assert!(contains_promo_command(&cmd), "expected promo command: {id}");
            assert!(is_promo_or_non_watch_command(&cmd));
        }
        assert!(!is_promo_browse_id("UC_x5XG1OV2P6uZZ5FSM9Ttw"));
        assert!(!is_promo_browse_id("FEwhat_to_watch"));
    }
}
