use crate::{
    Result, Store, StoreError, SubCleanupRules, import_history_with_conn, load_kv_json,
    save_kv_json, settings_from_value,
};
use chrono::DateTime;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::io::ErrorKind;
use url::Url;
use yt_core::types::{PlaylistItem, VideoItem};

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub subscriptions: usize,
    pub history: usize,
    pub playlists: usize,
    pub playlist_videos: usize,
}

impl std::fmt::Display for ImportReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Imported {} subscriptions, {} history entries, {} playlists ({} videos)",
            self.subscriptions, self.history, self.playlists, self.playlist_videos
        )
    }
}

fn invalid_data(msg: &str) -> StoreError {
    StoreError::Io(std::io::Error::new(ErrorKind::InvalidData, msg))
}

fn channel_id_from_url(u: &str) -> Option<String> {
    let i = u.find("/channel/")? + 9;
    let id: String = u[i..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    (id.len() == 24 || (id.starts_with("UC") && id.len() >= 4)).then_some(id)
}

fn extract_video_id_from_url(raw: &str) -> Option<String> {
    if let Ok(parsed) = Url::parse(raw) {
        if let Some((_, v)) = parsed.query_pairs().find(|(k, _)| k == "v") {
            let id: String = v
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if !id.is_empty() {
                return Some(id);
            }
        }
        if parsed.host_str() == Some("youtu.be")
            && let Some(seg) = parsed.path_segments().and_then(|mut s| s.next())
            && !seg.is_empty()
        {
            return Some(seg.to_string());
        }
        if let Some(rest) = parsed.path().strip_prefix("/shorts/") {
            let id: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if !id.is_empty() {
                return Some(id);
            }
        }
    }
    let after = raw.split("v=").nth(1)?;
    let id: String = after
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    (!id.is_empty()).then_some(id)
}

fn parse_iso8601(s: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(s.trim())
        .ok()
        .map(|d| d.timestamp())
}

fn unescape_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn opml_attr(attrs: &str, attr: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let needle = format!("{attr}={quote}");
        let mut search_from = 0;
        while let Some(rel) = attrs[search_from..].find(&needle) {
            let idx = search_from + rel;
            let boundary_ok = idx == 0 || attrs.as_bytes()[idx - 1].is_ascii_whitespace();
            if boundary_ok {
                let val = &attrs[idx + needle.len()..];
                if let Some(q) = val.find(quote) {
                    return Some(unescape_xml(&val[..q]));
                }
            }
            search_from = idx + needle.len();
        }
    }
    None
}

fn subscribe_tx(
    conn: &Connection,
    channel_id: &str,
    name: &str,
    avatar: Option<&str>,
    now: i64,
) -> Result<()> {
    let clean_avatar = avatar.map(str::trim).filter(|a| !a.is_empty());
    conn.execute(
        "INSERT INTO subscriptions(channel_id, name, avatar, added_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(channel_id) DO UPDATE SET
             name=CASE
                 WHEN excluded.name != '' AND excluded.name != subscriptions.channel_id THEN excluded.name
                 ELSE subscriptions.name
             END,
             avatar=COALESCE(excluded.avatar, subscriptions.avatar)",
        params![channel_id, name, clean_avatar, now],
    )?;
    Ok(())
}

fn existing_or_new_playlist_tx(
    conn: &Connection,
    name: &str,
    yt_id: Option<&str>,
    now: i64,
) -> Result<i64> {
    let existing: Option<(i64, Option<String>)> = conn
        .query_row(
            "SELECT id, yt_id FROM playlists
             WHERE name=?1 OR (protected=1 AND lower(name)=lower(?1))
             ORDER BY protected DESC, id ASC
             LIMIT 1",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((id, cur_yt_id)) = existing {
        if cur_yt_id.is_none()
            && let Some(yid) = yt_id.filter(|s| !s.is_empty())
        {
            conn.execute("UPDATE playlists SET yt_id=?2 WHERE id=?1", params![id, yid])?;
        }
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO playlists(name, created_at, yt_id) VALUES (?1, ?2, ?3)",
        params![name, now, yt_id.filter(|s| !s.is_empty())],
    )?;
    Ok(conn.last_insert_rowid())
}

fn playlist_add_tx(conn: &Connection, playlist_id: i64, v: &VideoItem, now: i64) -> Result<()> {
    if v.id.trim().is_empty() {
        return Ok(());
    }
    let json = serde_json::to_string(v)?;
    let pos: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM playlist_items WHERE playlist_id=?1",
            [playlist_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    conn.execute(
        "INSERT OR IGNORE INTO playlist_items(playlist_id, video_id, json, added_at, position)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![playlist_id, v.id, json, now, pos],
    )?;
    Ok(())
}

pub fn import_bytes(store: &Store, raw: &[u8]) -> Result<ImportReport> {
    let lossy = String::from_utf8_lossy(raw);
    let text = lossy.trim_start_matches('\u{feff}');
    let trimmed = text.trim_start();
    if trimmed.is_empty() {
        return Err(invalid_data("empty import payload"));
    }

    let now = yt_core::json::now_unix();
    let mut rep = ImportReport::default();

    // OPML / XML
    if trimmed.starts_with("<?xml") || trimmed.starts_with("<opml") {
        if !trimmed.to_ascii_lowercase().contains("<opml") {
            return Err(invalid_data("unrecognized XML format (expected OPML)"));
        }
        let mut conn = store.db.lock();
        let tx = conn.transaction()?;
        for part in text.split("<outline").skip(1) {
            let chunk = part.split('>').next().unwrap_or(part);
            if let Some(url) = opml_attr(chunk, "xmlUrl")
                && let Some(raw_id) = url.split("channel_id=").nth(1)
            {
                let id: String = raw_id
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .collect();
                if !id.is_empty() {
                    let name = opml_attr(chunk, "title")
                        .or_else(|| opml_attr(chunk, "text"))
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| id.clone());
                    subscribe_tx(&tx, &id, &name, None, now)?;
                    rep.subscriptions += 1;
                }
            }
        }
        tx.commit()?;
        return Ok(rep);
    }

    // JSON or FreeTube NDJSON
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            let pending_settings = {
                let mut conn = store.db.lock();
                let tx = conn.transaction()?;
                let s = import_json_value(&tx, &v, &mut rep, now)?;
                tx.commit()?;
                s
            };
            if let Some(s) = pending_settings {
                let parsed = settings_from_value(s);
                store.update_settings(|cur| *cur = parsed)?;
            }
            return Ok(rep);
        }

        // FreeTube .db = newline-delimited JSON
        let mut matched_any = false;
        {
            let mut conn = store.db.lock();
            let tx = conn.transaction()?;
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                if let Ok(v) = serde_json::from_str::<Value>(line)
                    && import_freetube_value(&tx, &v, &mut rep, now)?
                {
                    matched_any = true;
                }
            }
            if matched_any {
                tx.commit()?;
            }
        }
        if matched_any {
            return Ok(rep);
        }
        return Err(invalid_data("unrecognized JSON import format"));
    }

    // CSV (YouTube Takeout subscriptions.csv: Channel Id,Channel Url,Channel Title)
    let mut lines = text.lines();
    let header = lines.next().unwrap_or_default().to_lowercase();
    if header.contains("channel") {
        let mut conn = store.db.lock();
        let tx = conn.transaction()?;
        for line in lines {
            if line.trim().is_empty() {
                continue;
            }
            let cols = split_csv(line);
            if cols.is_empty() {
                continue;
            }
            let id = cols.iter().find_map(|c| {
                let t = c.trim();
                if t.starts_with("UC")
                    && t.len() >= 4
                    && t.chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
                {
                    Some(t.to_string())
                } else {
                    channel_id_from_url(t)
                }
            });
            if let Some(id) = id {
                let name = cols
                    .get(2)
                    .or_else(|| {
                        cols.get(1)
                            .filter(|c| !c.contains("/channel/") && !c.starts_with("UC"))
                    })
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| id.clone());
                subscribe_tx(&tx, &id, &name, None, now)?;
                rep.subscriptions += 1;
            }
        }
        tx.commit()?;
        return Ok(rep);
    }

    Err(invalid_data("unrecognized import format"))
}

fn split_csv(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut q = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if q && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => q = !q,
            ',' if !q => out.push(std::mem::take(&mut cur).trim().to_string()),
            _ => cur.push(c),
        }
    }
    out.push(cur.trim().to_string());
    out
}

fn import_json_value(
    tx: &Connection,
    v: &Value,
    rep: &mut ImportReport,
    now: i64,
) -> Result<Option<Value>> {
    // YouTubeRust / Stream Tube / Ferrotube full backup
    if v.get("youtuberust").is_some()
        || v.get("streamtube").is_some()
        || v.get("ferrotube").is_some()
    {
        for s in v["subscriptions"].as_array().into_iter().flatten() {
            if let (Some(id), Some(name)) = (s["channel_id"].as_str(), s["name"].as_str())
                && !id.trim().is_empty()
            {
                subscribe_tx(tx, id, name, s["avatar"].as_str(), now)?;
                rep.subscriptions += 1;
            }
        }
        for (idx, h) in v["history"].as_array().into_iter().flatten().enumerate() {
            if let Ok(vi) = serde_json::from_value::<VideoItem>(h["video"].clone()) {
                let watched_at = h["watched_at"]
                    .as_i64()
                    .unwrap_or_else(|| now - idx as i64);
                let progress = h["progress"].as_f64().unwrap_or(0.0);
                let duration = h["duration"]
                    .as_f64()
                    .unwrap_or_else(|| vi.duration_secs.unwrap_or(0) as f64);
                import_history_with_conn(tx, &vi, watched_at, progress, duration)?;
                rep.history += 1;
            }
        }
        for p in v["playlists"].as_array().into_iter().flatten() {
            let name = p["name"].as_str().unwrap_or("Imported");
            let yt_id = p["yt_id"].as_str();
            let id = existing_or_new_playlist_tx(tx, name, yt_id, now)?;
            rep.playlists += 1;
            for item in p["videos"].as_array().into_iter().flatten() {
                if let Ok(vi) = serde_json::from_value::<VideoItem>(item.clone()) {
                    playlist_add_tx(tx, id, &vi, now)?;
                    rep.playlist_videos += 1;
                }
            }
        }
        for sp in v["saved_playlists"].as_array().into_iter().flatten() {
            if let Ok(pl) = serde_json::from_value::<PlaylistItem>(sp.clone())
                && !pl.id.trim().is_empty()
            {
                let json = serde_json::to_string(&pl)?;
                tx.execute(
                    "INSERT OR REPLACE INTO saved_playlists(playlist_id, json, added_at) VALUES (?1, ?2, ?3)",
                    params![pl.id, json, now],
                )?;
            }
        }
        if let Some(arr) = v["sub_manager_whitelist"].as_array() {
            let mut merged: HashSet<String> = load_kv_json::<Vec<String>>(tx, "sub_manager_whitelist")
                .unwrap_or_default()
                .into_iter()
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty())
                .collect();
            for item in arr {
                if let Some(cid) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    merged.insert(cid.to_string());
                }
            }
            let mut list: Vec<String> = merged.into_iter().collect();
            list.sort();
            save_kv_json(tx, "sub_manager_whitelist", &list)?;
        }
        if let Some(rules_val) = v.get("sub_manager_rules").filter(|r| r.is_object())
            && let Ok(rules) = serde_json::from_value::<SubCleanupRules>(rules_val.clone())
        {
            save_kv_json(tx, "sub_manager_rules", &rules)?;
        }
        for entry in v["search_history"].as_array().into_iter().flatten() {
            let (raw_q, at) = if let Some(q) = entry.as_str() {
                (q, now)
            } else {
                let Some(q) = entry["query"].as_str() else {
                    continue;
                };
                (q, entry["at"].as_i64().unwrap_or(now))
            };
            let trimmed = raw_q.trim();
            if trimmed.is_empty() {
                continue;
            }
            tx.execute(
                "INSERT INTO search_history(query, at) VALUES (?1, ?2)
                 ON CONFLICT(query) DO UPDATE SET at = MAX(search_history.at, excluded.at)",
                params![trimmed, at],
            )?;
        }
        if let Some(ratings_obj) = v.get("ratings").and_then(Value::as_object) {
            for (vid, val) in ratings_obj {
                let trimmed = vid.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let rating = val
                    .as_i64()
                    .and_then(|n| i8::try_from(n).ok())
                    .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i8>().ok()));
                if let Some(r) = rating {
                    save_kv_json(tx, &format!("rating:{trimmed}"), &r.to_string())?;
                }
            }
        }
        let pending_settings = v.get("settings").filter(|s| s.is_object()).cloned();
        return Ok(pending_settings);
    }

    // NewPipe subscriptions JSON (or single FreeTube profile object)
    if let Some(subs) = v.get("subscriptions").and_then(Value::as_array) {
        let mut valid_any = subs.is_empty();
        for s in subs {
            let id = s["url"]
                .as_str()
                .and_then(channel_id_from_url)
                .or_else(|| {
                    s["id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(str::to_string)
                });
            if let Some(id) = id {
                valid_any = true;
                let name = s["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(&id);
                let avatar = s["thumbnail"].as_str();
                subscribe_tx(tx, &id, name, avatar, now)?;
                rep.subscriptions += 1;
            }
        }
        if valid_any {
            return Ok(None);
        }
        return Err(invalid_data("unrecognized subscriptions JSON format"));
    }

    // YouTube Takeout watch-history.json or FreeTube playlist array
    if let Some(arr) = v.as_array() {
        for (idx, e) in arr.iter().enumerate() {
            let Some(url) = e["titleUrl"].as_str() else {
                continue;
            };
            let Some(id) = extract_video_id_from_url(url) else {
                continue;
            };
            let raw_title = e["title"].as_str().unwrap_or("");
            let title = raw_title
                .strip_prefix("Watched ")
                .unwrap_or(raw_title)
                .to_string();
            let (channel_name, channel_id) = e["subtitles"]
                .as_array()
                .and_then(|a| a.first())
                .map(|s| {
                    (
                        s["name"].as_str().unwrap_or("").to_string(),
                        s["url"].as_str().and_then(channel_id_from_url),
                    )
                })
                .unwrap_or_default();
            let watched_at = e["time"]
                .as_str()
                .and_then(parse_iso8601)
                .unwrap_or_else(|| now - idx as i64);
            let vi = VideoItem {
                thumbnail: format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg"),
                id,
                title,
                channel_name,
                channel_id,
                ..Default::default()
            };
            import_history_with_conn(tx, &vi, watched_at, 0.0, 0.0)?;
            rep.history += 1;
        }
        let mut matched = rep.history > 0 || arr.is_empty();
        if rep.history == 0 {
            for p in arr {
                if import_freetube_value(tx, p, rep, now)? {
                    matched = true;
                }
            }
        }
        if !matched {
            return Err(invalid_data("unrecognized JSON array import format"));
        }
        return Ok(None);
    }

    if import_freetube_value(tx, v, rep, now)? {
        return Ok(None);
    }

    Err(invalid_data("unrecognized JSON object import format"))
}

fn freetube_video(v: &Value) -> Option<VideoItem> {
    let id = v["videoId"].as_str()?.trim().to_string();
    if id.is_empty() {
        return None;
    }
    let duration_secs = v["lengthSeconds"]
        .as_u64()
        .or_else(|| v["lengthSeconds"].as_str().and_then(|s| s.parse().ok()));
    Some(VideoItem {
        thumbnail: format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg"),
        title: v["title"].as_str().unwrap_or("").to_string(),
        channel_name: v["author"].as_str().unwrap_or("").to_string(),
        channel_id: v["authorId"].as_str().map(str::to_string),
        duration_secs,
        duration_text: duration_secs.map(yt_core::json::format_duration),
        id,
        ..Default::default()
    })
}

fn import_freetube_value(
    tx: &Connection,
    v: &Value,
    rep: &mut ImportReport,
    now: i64,
) -> Result<bool> {
    // Profile with subscriptions
    if let Some(subs) = v["subscriptions"].as_array() {
        for s in subs {
            if let Some(id) = s["id"].as_str().map(str::trim).filter(|id| !id.is_empty()) {
                let name = s["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(id);
                subscribe_tx(tx, id, name, s["thumbnail"].as_str(), now)?;
                rep.subscriptions += 1;
            }
        }
        return Ok(true);
    }

    // Playlist
    if let Some(videos) = v["videos"].as_array() {
        let name = v["playlistName"]
            .as_str()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or("Imported playlist");
        let id = existing_or_new_playlist_tx(tx, name, None, now)?;
        rep.playlists += 1;
        for item in videos {
            if let Some(vi) = freetube_video(item) {
                playlist_add_tx(tx, id, &vi, now)?;
                rep.playlist_videos += 1;
            }
        }
        return Ok(true);
    }

    // History entry
    if v.get("timeWatched").is_some() {
        if let Some(mut vi) = freetube_video(v) {
            vi.views_text = v["viewCount"]
                .as_u64()
                .map(|c| format!("{} views", yt_core::json::compact_number(c)));
            let raw_ts = v["timeWatched"]
                .as_i64()
                .or_else(|| v["timeWatched"].as_f64().map(|x| x as i64))
                .unwrap_or(now);
            let watched_at = if raw_ts > 1_000_000_000_000 {
                raw_ts / 1000
            } else {
                raw_ts
            };
            let progress = v["watchProgress"].as_f64().unwrap_or(0.0);
            let duration = vi.duration_secs.unwrap_or(0) as f64;
            import_history_with_conn(tx, &vi, watched_at, progress, duration)?;
            rep.history += 1;
        }
        return Ok(true);
    }

    Ok(false)
}

pub fn export_backup_json(store: &Store) -> Result<String> {
    let subs = store.subscriptions();
    let history: Vec<Value> = store
        .history_list("", usize::MAX)
        .into_iter()
        .map(|h| {
            json!({
                "video": h.video,
                "watched_at": h.watched_at,
                "progress": h.progress,
                "duration": h.duration,
            })
        })
        .collect();
    let playlists: Vec<Value> = store
        .playlists()
        .into_iter()
        .map(|p| {
            json!({
                "name": p.name,
                "protected": p.protected,
                "yt_id": p.yt_id,
                "videos": store.playlist_items(p.id),
            })
        })
        .collect();
    let saved_playlists = store.saved_playlists();
    let mut whitelist: Vec<String> = store.subscription_whitelist().into_iter().collect();
    whitelist.sort();
    let sub_manager_rules = store.sub_cleanup_rules();
    let search_history: Vec<Value> = store
        .search_history_entries()
        .into_iter()
        .map(|(query, at)| {
            json!({
                "query": query,
                "at": at,
            })
        })
        .collect();
    let ratings: BTreeMap<String, i8> = store.all_ratings();
    let doc = json!({
        "youtuberust": 2,
        "subscriptions": subs,
        "history": history,
        "playlists": playlists,
        "saved_playlists": saved_playlists,
        "sub_manager_whitelist": whitelist,
        "sub_manager_rules": sub_manager_rules,
        "search_history": search_history,
        "ratings": ratings,
        "settings": *store.settings_snapshot(),
    });
    Ok(serde_json::to_string_pretty(&doc)?)
}

pub fn export_subscriptions_csv(store: &Store) -> String {
    let subs = store.subscriptions();
    let mut s = String::from("Channel Id,Channel Url,Channel Title\n");
    for c in &subs {
        let escaped_name = c.name.replace(['\r', '\n'], " ").replace('"', "\"\"");
        let _ = writeln!(
            s,
            "{},https://www.youtube.com/channel/{},\"{}\"",
            c.channel_id, c.channel_id, escaped_name
        );
    }
    s
}

pub fn export_subscriptions_opml(store: &Store) -> String {
    let subs = store.subscriptions();
    let mut s = String::from(
        "<opml version=\"1.1\"><body><outline text=\"YouTube Subscriptions\" title=\"YouTube Subscriptions\">\n",
    );
    for c in &subs {
        let name = escape_xml(&c.name);
        let id = escape_xml(&c.channel_id);
        let _ = writeln!(
            s,
            "<outline text=\"{name}\" title=\"{name}\" type=\"rss\" xmlUrl=\"https://www.youtube.com/feeds/videos.xml?channel_id={id}\"/>"
        );
    }
    s.push_str("</outline></body></opml>\n");
    s
}

pub fn export_subscriptions_newpipe_json(store: &Store) -> Result<String> {
    let subs = store.subscriptions();
    let doc = json!({
        "app_version": "0.27.0",
        "app_version_int": 1000,
        "subscriptions": subs.iter().map(|c| json!({
            "service_id": 0,
            "url": format!("https://www.youtube.com/channel/{}", c.channel_id),
            "name": c.name,
        })).collect::<Vec<_>>(),
    });
    Ok(serde_json::to_string_pretty(&doc)?)
}

fn push_csv_field(out: &mut String, field: &str) {
    if field.contains([',', '"', '\n', '\r']) {
        out.push('"');
        for ch in field.chars() {
            if ch == '"' {
                out.push_str("\"\"");
            } else {
                out.push(ch);
            }
        }
        out.push('"');
    } else {
        out.push_str(field);
    }
}

pub fn export_history_json(store: &Store) -> Result<String> {
    store.export_history_json()
}

pub fn export_history_csv(store: &Store) -> Result<String> {
    store.export_history_csv()
}

impl Store {
    pub fn export_history_json(&self) -> Result<String> {
        let entries: Vec<Value> = self
            .history_list("", usize::MAX)
            .into_iter()
            .map(|h| {
                json!({
                    "video_id": h.video.id,
                    "title": h.video.title,
                    "channel": h.video.channel_name,
                    "channel_id": h.video.channel_id,
                    "watched_at": h.watched_at,
                    "position_secs": h.progress,
                    "duration_secs": h.duration,
                })
            })
            .collect();
        Ok(serde_json::to_string_pretty(&entries)?)
    }

    pub fn export_history_csv(&self) -> Result<String> {
        let entries = self.history_list("", usize::MAX);
        let mut out =
            String::from("video_id,title,channel,watched_at,position_secs,duration_secs\n");
        for h in &entries {
            push_csv_field(&mut out, &h.video.id);
            out.push(',');
            push_csv_field(&mut out, &h.video.title);
            out.push(',');
            push_csv_field(&mut out, &h.video.channel_name);
            let _ = writeln!(out, ",{},{},{}", h.watched_at, h.progress, h.duration);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{TempDir, sample_video};
    use std::collections::BTreeMap;
    use yt_core::{AuthSession, TvOAuthTokens, WebCookieSession};

    #[test]
    fn opml_roundtrip() {
        let dir1 = TempDir::new("opml_src");
        let src = Store::open(dir1.path().to_path_buf()).unwrap();
        src.subscribe("UCsBjURrPoezykLs9EqgamOA", "Fireship & \"Friends\"", None);
        src.subscribe("UC_x5XG1OV2P6uZZ5FSM9Ttw", "Google for Developers", None);

        let xml = export_subscriptions_opml(&src);
        let dir2 = TempDir::new("opml_dst");
        let dst = Store::open(dir2.path().to_path_buf()).unwrap();
        let rep = import_bytes(&dst, xml.as_bytes()).unwrap();
        assert_eq!(rep.subscriptions, 2);

        let subs = dst.subscriptions();
        assert_eq!(subs.len(), 2);
        assert!(
            subs.iter()
                .any(|s| s.channel_id == "UCsBjURrPoezykLs9EqgamOA"
                    && s.name == "Fireship & \"Friends\"")
        );
    }

    #[test]
    fn takeout_csv_roundtrip() {
        let dir1 = TempDir::new("csv_src");
        let src = Store::open(dir1.path().to_path_buf()).unwrap();
        src.subscribe("UCsBjURrPoezykLs9EqgamOA", "One, \"Two\" & Three", None);
        src.subscribe("UC_x5XG1OV2P6uZZ5FSM9Ttw", "Plain Channel", None);

        let csv = export_subscriptions_csv(&src);
        let dir2 = TempDir::new("csv_dst");
        let dst = Store::open(dir2.path().to_path_buf()).unwrap();
        let rep = import_bytes(&dst, csv.as_bytes()).unwrap();
        assert_eq!(rep.subscriptions, 2);

        let subs = dst.subscriptions();
        assert!(
            subs.iter()
                .any(|s| s.channel_id == "UCsBjURrPoezykLs9EqgamOA"
                    && s.name == "One, \"Two\" & Three")
        );
    }

    #[test]
    fn takeout_watch_history_strips_watched_and_ignores_history_disabled() {
        let dir = TempDir::new("takeout_hist");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        store
            .update_settings(|s| {
                s.history_enabled = false;
            })
            .unwrap();

        let json_bytes = br#"[
            {
                "header": "YouTube",
                "title": "Watched Rust in 100 Seconds",
                "titleUrl": "https://www.youtube.com/watch?v=5C_HPTJg5ek",
                "subtitles": [{
                    "name": "Fireship",
                    "url": "https://www.youtube.com/channel/UCsBjURrPoezykLs9EqgamOA"
                }],
                "time": "2024-05-01T12:00:00Z"
            }
        ]"#;

        let rep = import_bytes(&store, json_bytes).unwrap();
        assert_eq!(rep.history, 1);

        let hist = store.history_list("", 10);
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].video.id, "5C_HPTJg5ek");
        assert_eq!(hist[0].video.title, "Rust in 100 Seconds");
        assert_eq!(hist[0].video.channel_name, "Fireship");
        assert_eq!(
            hist[0].video.channel_id.as_deref(),
            Some("UCsBjURrPoezykLs9EqgamOA")
        );
        let expected_ts = DateTime::parse_from_rfc3339("2024-05-01T12:00:00Z")
            .unwrap()
            .timestamp();
        assert_eq!(hist[0].watched_at, expected_ts);
    }

    #[test]
    fn newpipe_json_roundtrip() {
        let dir1 = TempDir::new("newpipe_src");
        let src = Store::open(dir1.path().to_path_buf()).unwrap();
        src.subscribe("UCsBjURrPoezykLs9EqgamOA", "Fireship", None);

        let json = export_subscriptions_newpipe_json(&src).unwrap();
        let dir2 = TempDir::new("newpipe_dst");
        let dst = Store::open(dir2.path().to_path_buf()).unwrap();
        let rep = import_bytes(&dst, json.as_bytes()).unwrap();
        assert_eq!(rep.subscriptions, 1);
        assert!(dst.is_subscribed("UCsBjURrPoezykLs9EqgamOA"));
    }

    #[test]
    fn freetube_db_ndjson_import() {
        let dir = TempDir::new("freetube");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        let ndjson = concat!(
            r#"{"_id":"allChannels","name":"All Channels","subscriptions":[{"id":"UC1111111111111111111111","name":"Channel A","thumbnail":"https://example.com/a.jpg"}]}"#,
            "\n",
            r#"{"playlistName":"Rust Watch","videos":[{"videoId":"vid00000001","title":"Async Traits","author":"Channel A","authorId":"UC1111111111111111111111","lengthSeconds":420}]}"#,
            "\n",
            r#"{"videoId":"vid00000002","title":"Zero Copy","author":"Channel B","authorId":"UC2222222222222222222222","lengthSeconds":180,"timeWatched":1700000000000,"watchProgress":95.5,"viewCount":12500}"#,
            "\n"
        );

        let rep = import_bytes(&store, ndjson.as_bytes()).unwrap();
        assert_eq!(rep.subscriptions, 1);
        assert_eq!(rep.playlists, 1);
        assert_eq!(rep.playlist_videos, 1);
        assert_eq!(rep.history, 1);

        assert!(store.is_subscribed("UC1111111111111111111111"));
        let pls = store.playlists();
        let rust_pl = pls.iter().find(|p| p.name == "Rust Watch").unwrap();
        assert_eq!(rust_pl.count, 1);
        let hist = store.history_list("", 10);
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].watched_at, 1_700_000_000);
        assert_eq!(hist[0].progress, 95.5);
        assert_eq!(hist[0].duration, 180.0);
        assert_eq!(hist[0].video.views_text.as_deref(), Some("12.5K views"));
    }

    #[test]
    fn full_backup_roundtrip_excludes_auth_secrets() {
        let dir1 = TempDir::new("backup_src");
        let src = Store::open(dir1.path().to_path_buf()).unwrap();

        let mut cookies = BTreeMap::new();
        cookies.insert("SAPISID".into(), "TOP_SECRET_SAPISID".into());
        cookies.insert("__Secure-3PSID".into(), "TOP_SECRET_3PSID".into());
        let auth = AuthSession {
            tv: Some(TvOAuthTokens {
                access_token: "TOP_SECRET_ACCESS".into(),
                refresh_token: "TOP_SECRET_REFRESH".into(),
                expires_at: 9_999_999_999,
            }),
            web: Some(WebCookieSession {
                cookies,
                user_session_id: Some("TOP_SECRET_UID".into()),
                channel_syncid: None,
                session_index: 0,
            }),
            ..Default::default()
        };
        src.auth_session_save(Some(&auth));
        let mut cookies_b = BTreeMap::new();
        cookies_b.insert("SAPISID".into(), "VAULT_SECRET_SAPISID_B".into());
        let auth_b = AuthSession {
            tv: Some(TvOAuthTokens {
                access_token: "VAULT_SECRET_ACCESS_B".into(),
                refresh_token: "VAULT_SECRET_REFRESH_B".into(),
                expires_at: 9_999_999_999,
            }),
            web: Some(WebCookieSession {
                cookies: cookies_b,
                user_session_id: Some("VAULT_SECRET_UID_B".into()),
                channel_syncid: None,
                session_index: 0,
            }),
            account: Some(yt_core::AccountInfo {
                name: "Account B".into(),
                email: Some("b@example.com".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let studio_b = yt_core::StudioOAuthTokens {
            client_id: "cid_b".into(),
            client_secret: "VAULT_SECRET_STUDIO_CLIENT".into(),
            access_token: "VAULT_SECRET_STUDIO_ACCESS".into(),
            refresh_token: "VAULT_SECRET_STUDIO_REFRESH".into(),
            expires_at: 9_999_999_999,
            ..Default::default()
        };
        let _ = src.account_upsert_and_activate(auth_b, Some(studio_b), false);

        src.subscribe("UC1", "Channel One", Some("https://example.com/av.jpg"));
        let v1 = sample_video("v1", "Video One", false);
        src.import_history_entry(&v1, 1_700_000_123, 33.5, 100.0);
        let pid = src.playlist_create("Custom List");
        src.playlist_set_yt_id(pid, Some("PL_CUSTOM"));
        src.playlist_add(pid, &v1);
        src.save_playlist(
            &PlaylistItem {
                id: "PL_SAVED".into(),
                title: "Saved Remote".into(),
                ..Default::default()
            },
            true,
        );
        src.update_settings(|s| {
            s.theater_mode = true;
            s.shorts_autoadvance = true;
        })
        .unwrap();
        src.set_subscription_whitelisted("UC1", true);
        src.set_subscription_whitelisted("UC_WH", true);
        let custom_rules = SubCleanupRules {
            remove_banned: false,
            remove_low_interaction: true,
            inactive_watch_days: 45,
            min_watched_videos: 3,
            remove_inactive_uploads: true,
            inactive_upload_days: 180,
        };
        src.save_sub_cleanup_rules(&custom_rules);
        src.search_history_add("rust async");
        src.search_history_add("yt backup");
        src.set_rating("v1", 1);
        src.set_rating("v2", -1);

        let backup = export_backup_json(&src).unwrap();
        let exported_val: Value = serde_json::from_str(&backup).unwrap();
        assert_eq!(exported_val["youtuberust"], 2);
        assert!(!backup.contains("TOP_SECRET_SAPISID"));
        assert!(!backup.contains("TOP_SECRET_3PSID"));
        assert!(!backup.contains("TOP_SECRET_ACCESS"));
        assert!(!backup.contains("TOP_SECRET_REFRESH"));
        assert!(!backup.contains("TOP_SECRET_UID"));
        assert!(!backup.contains("auth_session"));
        assert!(!backup.contains("auth_accounts_v1"));
        assert!(!backup.contains("VAULT_SECRET_SAPISID_B"));
        assert!(!backup.contains("VAULT_SECRET_ACCESS_B"));
        assert!(!backup.contains("VAULT_SECRET_REFRESH_B"));
        assert!(!backup.contains("VAULT_SECRET_UID_B"));
        assert!(!backup.contains("VAULT_SECRET_STUDIO_CLIENT"));
        assert!(!backup.contains("VAULT_SECRET_STUDIO_ACCESS"));
        assert!(!backup.contains("VAULT_SECRET_STUDIO_REFRESH"));

        let dir2 = TempDir::new("backup_dst");
        let dst = Store::open(dir2.path().to_path_buf()).unwrap();
        dst.set_subscription_whitelisted("UC_EXISTING", true);
        let rep = import_bytes(&dst, backup.as_bytes()).unwrap();
        assert_eq!(rep.subscriptions, 1);
        assert_eq!(rep.history, 1);
        assert!(rep.playlists >= 3);
        assert_eq!(rep.playlist_videos, 1);

        assert!(dst.auth_session_load().is_none());
        assert!(dst.accounts_vault_load().accounts.is_empty());
        assert!(dst.is_subscribed("UC1"));
        assert!(dst.is_playlist_saved("PL_SAVED"));
        assert_eq!(dst.playlist_by_yt_id("PL_CUSTOM"), Some(
            dst.playlists()
                .iter()
                .find(|p| p.name == "Custom List")
                .unwrap()
                .id
        ));
        let hist = dst.history_list("", 10);
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].watched_at, 1_700_000_123);
        assert_eq!(hist[0].progress, 33.5);
        assert!(dst.settings_snapshot().theater_mode);
        assert!(dst.settings_snapshot().shorts_autoadvance);

        let wl = dst.subscription_whitelist();
        assert!(wl.contains("UC1"));
        assert!(wl.contains("UC_WH"));
        assert!(wl.contains("UC_EXISTING"));
        assert_eq!(dst.sub_cleanup_rules(), custom_rules);
        assert_eq!(dst.search_history("", 10).len(), 2);
        assert_eq!(dst.rating("v1"), 1);
        assert_eq!(dst.rating("v2"), -1);
    }

    #[test]
    fn v1_backup_still_imports_cleanly() {
        let dir = TempDir::new("backup_v1");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let v1_json = serde_json::json!({
            "youtuberust": 1,
            "subscriptions": [{
                "channel_id": "UC_V1",
                "name": "V1 Channel",
                "avatar": null
            }],
            "history": [],
            "playlists": [],
            "saved_playlists": [],
            "settings": {
                "hide_shorts": true
            }
        });
        let bytes = serde_json::to_vec(&v1_json).unwrap();
        let rep = import_bytes(&store, &bytes).unwrap();
        assert_eq!(rep.subscriptions, 1);
        assert!(store.is_subscribed("UC_V1"));
        assert!(store.settings_snapshot().hide_shorts);
    }

    #[test]
    fn unrecognized_inputs_return_invalid_data() {
        let dir = TempDir::new("invalid_import");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        for bad in [
            b"".as_slice(),
            b"not a valid format",
            b"{bad json",
            br#"{"unrelated": 42}"#,
            b"[1, 2, 3]",
            b"<?xml version=\"1.0\"?><rss></rss>",
        ] {
            let err = import_bytes(&store, bad).unwrap_err();
            match err {
                StoreError::Io(io_err) => assert_eq!(io_err.kind(), ErrorKind::InvalidData),
                other => panic!("expected InvalidData Io error, got {other:?}"),
            }
        }
    }

    #[test]
    fn export_history_json_and_csv_and_prune_older_than() {
        let dir = TempDir::new("history_export_prune");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let snap = store.settings_snapshot();
        assert_eq!(snap.history_max_days, 0);
        assert!(snap.infinite_scroll);

        let now = yt_core::json::now_unix();
        let mut old_v = sample_video("old1", "Old \"Quote\", Video\nLine2", false);
        old_v.channel_name = "Chan, A".into();
        let mut recent_v = sample_video("new1", "Fresh Video", false);
        recent_v.channel_name = "Chan B".into();

        store.import_history_entry(&old_v, now - 10 * 86_400, 12.5, 100.0);
        store.import_history_entry(&recent_v, now - 2 * 86_400, 45.0, 240.0);

        let json_str = store.export_history_json().unwrap();
        let parsed: Vec<Value> = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0]["video_id"], "new1");
        assert_eq!(parsed[1]["video_id"], "old1");

        let csv_str = store.export_history_csv().unwrap();
        assert!(csv_str.starts_with("video_id,title,channel,watched_at,position_secs,duration_secs\n"));
        assert!(csv_str.contains("new1,Fresh Video,Chan B,"));
        assert!(csv_str.contains("old1,\"Old \"\"Quote\"\", Video\nLine2\",\"Chan, A\","));

        assert_eq!(store.prune_history_older_than(0), 0);
        assert_eq!(store.history_list("", 10).len(), 2);

        let removed = store.prune_history_older_than(5);
        assert_eq!(removed, 1);
        let remaining = store.history_list("", 10);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].video.id, "new1");
    }
}
