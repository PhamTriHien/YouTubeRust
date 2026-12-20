use crate::{Result, Settings, Store, StoreError, settings_from_value};
use serde_json::{Value, json};
use std::io::ErrorKind;

fn invalid_data(msg: &str) -> StoreError {
    StoreError::Io(std::io::Error::new(ErrorKind::InvalidData, msg))
}

pub fn export_settings_json(store: &Store) -> Result<String> {
    let doc = json!({
        "youtuberust": 3,
        "exported_at": yt_core::json::now_unix(),
        "settings": (*store.settings_snapshot()).clone(),
    });
    Ok(serde_json::to_string_pretty(&doc)?)
}

pub fn import_settings_bytes(store: &Store, raw: &[u8]) -> Result<()> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| invalid_data("invalid UTF-8 JSON"))?
        .trim_start_matches('\u{feff}')
        .trim();
    if text.is_empty() {
        return Err(invalid_data("empty settings import payload"));
    }

    let value: Value = serde_json::from_str(text)
        .map_err(|e| invalid_data(&format!("invalid settings JSON: {e}")))?;
    let Some(obj) = value.as_object() else {
        return Err(invalid_data("expected a JSON object"));
    };

    let settings_val = if let Some(inner) = obj.get("settings") {
        if !inner.is_object() {
            return Err(invalid_data("settings field must be a JSON object"));
        }
        inner.clone()
    } else {
        let default_obj = serde_json::to_value(Settings::default())?;
        let has_known_key = default_obj
            .as_object()
            .is_some_and(|keys| obj.keys().any(|k| keys.contains_key(k)));
        if !has_known_key {
            return Err(invalid_data("JSON object contains no recognized settings"));
        }
        value
    };

    let parsed = settings_from_value(settings_val);
    store.update_settings(|s| *s = parsed)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::TempDir;

    #[test]
    fn settings_json_roundtrip() {
        let dir_src = TempDir::new("port_settings_src");
        let src = Store::open(dir_src.path().to_path_buf()).unwrap();
        src.update_settings(|s| {
            s.theme = "light".into();
            s.region = "VN".into();
            s.language = "vi".into();
            s.default_quality = 1440;
            s.hide_shorts = true;
            s.ui_language = "vi".into();
            s.volume = 45.0;
        })
        .unwrap();

        let json = export_settings_json(&src).unwrap();
        let doc: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(doc["youtuberust"], 3);
        assert!(doc["exported_at"].as_i64().is_some());
        assert!(doc.get("subscriptions").is_none());
        assert!(doc.get("history").is_none());
        assert!(doc.get("playlists").is_none());

        let dir_dst = TempDir::new("port_settings_dst");
        let dst = Store::open(dir_dst.path().to_path_buf()).unwrap();
        let mut with_bom = b"\xEF\xBB\xBF".to_vec();
        with_bom.extend_from_slice(json.as_bytes());
        import_settings_bytes(&dst, &with_bom).unwrap();

        let snap = dst.settings_snapshot();
        assert_eq!(snap.theme, "light");
        assert_eq!(snap.region, "VN");
        assert_eq!(snap.language, "vi");
        assert_eq!(snap.default_quality, 1440);
        assert!(snap.hide_shorts);
        assert_eq!(snap.ui_language, "vi");
        assert_eq!(snap.volume, 45.0);
    }

    #[test]
    fn legacy_backup_restores_settings_and_ignores_local_lists() {
        let dir = TempDir::new("port_settings_legacy");
        let store = Store::open(dir.path().to_path_buf()).unwrap();
        let legacy = json!({
            "youtuberust": 2,
            "subscriptions": [{ "channel_id": "UC1", "name": "Ignored" }],
            "history": [{ "video": { "id": "v1", "title": "Ignored" }, "watched_at": 1 }],
            "playlists": [{ "name": "Ignored", "videos": [] }],
            "saved_playlists": [{ "id": "PL1", "title": "Ignored" }],
            "search_history": [{ "query": "ignored", "at": 1 }],
            "sub_manager_whitelist": ["UC1"],
            "ratings": { "v1": 1 },
            "settings": {
                "theme": "light",
                "default_quality": 720,
                "sponsorblock": false,
                "search_history_enabled": false,
                "history_max_days": 30
            }
        });
        let raw = serde_json::to_vec(&legacy).unwrap();
        import_settings_bytes(&store, &raw).unwrap();

        let snap = store.settings_snapshot();
        assert_eq!(snap.theme, "light");
        assert_eq!(snap.default_quality, 720);
        assert!(!snap.sponsorblock);

        // Direct settings JSON object is also accepted.
        let direct = br#"{ "language": "ja", "volume": 30.0 }"#;
        import_settings_bytes(&store, direct).unwrap();
        assert_eq!(store.settings_snapshot().language, "ja");
        assert_eq!(store.settings_snapshot().volume, 30.0);
    }

    #[test]
    fn rejects_invalid_or_unrelated_json() {
        let dir = TempDir::new("port_settings_invalid");
        let store = Store::open(dir.path().to_path_buf()).unwrap();

        assert!(import_settings_bytes(&store, b"").is_err());
        assert!(import_settings_bytes(&store, b"{not json").is_err());
        assert!(import_settings_bytes(&store, b"[]").is_err());
        assert!(import_settings_bytes(&store, b"{\"unrelated\": 123}").is_err());
        assert!(import_settings_bytes(&store, b"{\"subscriptions\": []}").is_err());
        assert!(import_settings_bytes(&store, b"{\"settings\": []}").is_err());
        assert!(import_settings_bytes(&store, &[0xFF, 0xFE]).is_err());
    }
}
