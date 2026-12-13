use crate::state::{AppContext, AuthState, NavState, PlayerState, UpdateState};
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use yt_services::SB_CATEGORIES;
use yt_store::sync::{LanSyncHost, LanSyncInfo, SyncMergeStats, lan_sync_exchange};
use yt_store::{Settings, portability};

fn validate_proxy_url(raw: &str) -> Result<(), &'static str> {
    if raw.is_empty() {
        return Ok(());
    }
    if raw.chars().any(char::is_whitespace) {
        return Err("Proxy URL cannot contain spaces");
    }
    let lower = raw.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .or_else(|| lower.strip_prefix("socks5://"))
        .or_else(|| lower.strip_prefix("socks5h://"))
        .ok_or("Proxy URL must start with http://, https://, socks5://, or socks5h://")?;
    if rest.is_empty() || rest.starts_with('/') {
        return Err("Proxy URL must include a host");
    }
    Ok(())
}

fn validate_http_url(raw: &str) -> Result<(), &'static str> {
    if raw.is_empty() || raw.chars().any(char::is_whitespace) {
        return Err("Enter a valid http:// or https:// server URL");
    }
    let lower = raw.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .ok_or("Server URL must start with http:// or https://")?;
    if rest.is_empty() || rest.starts_with('/') {
        return Err("Server URL must include a host");
    }
    Ok(())
}

fn sb_category_label(lang: &str, cat: &str, default_label: &'static str) -> &'static str {
    if lang == "vi" {
        match cat {
            "sponsor" => crate::i18n::tr(lang, "Sponsor"),
            "selfpromo" => crate::i18n::tr(lang, "Self-promo"),
            "interaction" => crate::i18n::tr(lang, "Interaction"),
            "intro" => crate::i18n::tr(lang, "Intro"),
            "outro" => crate::i18n::tr(lang, "Outro"),
            "preview" => crate::i18n::tr(lang, "Preview"),
            "music_offtopic" => crate::i18n::tr(lang, "Music Off-topic"),
            "filler" => crate::i18n::tr(lang, "Filler"),
            _ => crate::i18n::tr(lang, default_label),
        }
    } else {
        crate::i18n::tr(lang, default_label)
    }
}

fn open_folder(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer").arg(dir).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(dir).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android"), not(target_os = "ios")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = dir;
    }
}

fn share_exported_file(path: &Path, mime: &str) {
    #[cfg(target_os = "android")]
    crate::android::share_file(path, mime);
    #[cfg(not(target_os = "android"))]
    let _ = (path, mime);
}

fn apply_synced_state(
    ctx: &AppContext,
    mut auth: AuthState,
    mut nav: NavState,
    mut player: PlayerState,
    mut drafts: (Signal<String>, Signal<String>, Signal<String>),
    auth_updated: bool,
) {
    let updated = (*ctx.store.settings_snapshot()).clone();
    let cfg = yt_store::settings_to_client_config(&updated);
    if ctx.yt.update_config(cfg).is_ok() {
        let http = ctx.yt.http_client();
        ctx.proxy.update_http_client(http.clone());
        ctx.services.update_http_client(http);
    }
    drafts.0.set(updated.proxy.clone());
    drafts.1.set(updated.sponsorblock_server.clone());
    drafts.2.set(updated.sb_user_id.clone());
    player.theater.set(updated.theater_mode);
    player.volume.set((updated.volume / 100.0).clamp(0.0, 1.0));
    player.playback_rate.set(updated.default_speed);
    nav.settings.set(updated);
    if auth_updated {
        let vault = ctx.store.accounts_vault_load();
        let active = vault
            .active_id
            .as_deref()
            .and_then(|id| vault.accounts.iter().find(|a| a.id == id));
        ctx.uploads
            .on_account_changed(active.map(|a| a.id.as_str()));
        ctx.yt.swap_account_session(
            active.map(|a| a.session.clone()),
            active.and_then(|a| a.studio_oauth.clone()),
        );
        ctx.store.clear_caches();
        ctx.proxy.clear_remote_entries();
        auth.apply_vault(vault, &ctx.yt);
    } else {
        auth.refresh_from_client(&ctx.yt, &ctx.store);
    }
    nav.bump_subs();
    nav.bump_playlists();
}

fn format_sync_summary(lang: &str, stats: &SyncMergeStats, auth_updated: bool) -> String {
    let base = if lang == "vi" {
        format!(
            "Đã đồng bộ: +{} kênh đăng ký, {} lịch sử, {} danh sách (+{} video), +{} danh sách đã lưu, +{} tìm kiếm, {} đánh giá",
            stats.subscriptions_added,
            stats.history_merged,
            stats.playlists_merged,
            stats.playlist_videos_added,
            stats.saved_playlists_added,
            stats.search_history_added,
            stats.ratings_merged,
        )
    } else {
        format!(
            "Synced: +{} subscriptions, {} history, {} playlists (+{} videos), +{} saved playlists, +{} searches, {} ratings",
            stats.subscriptions_added,
            stats.history_merged,
            stats.playlists_merged,
            stats.playlist_videos_added,
            stats.saved_playlists_added,
            stats.search_history_added,
            stats.ratings_merged,
        )
    };
    if auth_updated {
        if lang == "vi" {
            format!("{base} · Đã cập nhật đăng nhập")
        } else {
            format!("{base} · Sign-in updated")
        }
    } else {
        base
    }
}

#[component]
pub fn SettingsPage() -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let mut nav = use_context::<NavState>();
    let mut player = use_context::<PlayerState>();
    let update = use_context::<UpdateState>();
    let s = nav.settings.read().clone();

    let mut proxy_draft = use_signal(|| s.proxy.clone());
    let mut sb_server_draft = use_signal(|| s.sponsorblock_server.clone());
    let mut sb_uid_draft = use_signal(|| s.sb_user_id.clone());
    let mut signing_out = use_signal(|| false);
    let mut sb_status = use_signal(|| None::<(bool, String)>);
    let mut sb_stats = use_signal(|| None::<Result<(u64, u64, f64), String>>);
    let mut sb_stats_loading = use_signal(|| false);
    let mut sb_stats_reload = use_signal(|| 0u64);
    let mut sb_stats_key = use_signal(|| None::<(bool, String, String, u64)>);
    let mut sb_stats_seq = use_signal(|| 0u64);
    let mut network_status = use_signal(|| None::<(bool, String)>);
    let mut storage_status = use_signal(|| None::<(bool, String)>);
    let mut import_status = use_signal(|| None::<(bool, String)>);
    let mut last_export_path = use_signal(|| None::<std::path::PathBuf>);
    let mut confirm_reset = use_signal(|| false);

    let lan_host_slot = use_hook(|| Arc::new(Mutex::new(None::<LanSyncHost>)));
    let mut lan_host_info = use_signal(|| None::<LanSyncInfo>);
    let mut lan_host_starting = use_signal(|| false);
    let mut lan_host_include_auth = use_signal(|| false);
    let mut lan_host_copied = use_signal(|| false);
    let mut lan_host_copy_seq = use_signal(|| 0u64);
    let mut lan_host_status = use_signal(|| None::<(bool, String)>);
    let mut lan_host_epoch = use_signal(|| 0u64);

    let mut lan_client_target = use_signal(String::new);
    let mut lan_client_pin = use_signal(String::new);
    let mut lan_client_include_auth = use_signal(|| false);
    let mut lan_client_syncing = use_signal(|| false);
    let mut lan_client_status = use_signal(|| None::<(bool, String)>);

    {
        let host_drop = Arc::clone(&lan_host_slot);
        use_drop(move || {
            if let Ok(mut guard) = host_drop.lock()
                && let Some(mut host) = guard.take()
            {
                host.stop();
            }
        });
    }

    let ctx_sb = ctx.clone();
    use_effect(move || {
        let cur = nav.settings.read();
        let enabled = cur.sponsorblock;
        let server = cur.sponsorblock_server.trim().trim_end_matches('/').to_string();
        let uid = cur.sb_user_id.trim().to_string();
        drop(cur);
        let tick = *sb_stats_reload.read();
        let key = (enabled, server.clone(), uid.clone(), tick);
        if sb_stats_key.peek().as_ref() == Some(&key) {
            return;
        }
        sb_stats_key.set(Some(key));

        if !enabled || server.is_empty() || uid.is_empty() {
            sb_stats.set(None);
            sb_stats_loading.set(false);
            return;
        }

        let seq = *sb_stats_seq.peek() + 1;
        sb_stats_seq.set(seq);
        sb_stats_loading.set(true);
        let http = ctx_sb.yt.http_client();
        spawn(async move {
            let endpoint = format!("{server}/api/userInfo");
            let res = match http
                .get(&endpoint)
                .query(&[("userID", uid.as_str())])
                .send()
                .await
            {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if status == 404 {
                        Ok((0, 0, 0.0))
                    } else if status >= 400 {
                        Err(format!("HTTP {status}"))
                    } else {
                        match resp.json::<serde_json::Value>().await {
                            Ok(v) => {
                                let num = |k: &str| {
                                    v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0)
                                };
                                Ok((
                                    num("segmentCount") as u64,
                                    num("viewCount") as u64,
                                    num("minutesSaved"),
                                ))
                            }
                            Err(e) => Err(e.to_string()),
                        }
                    }
                }
                Err(e) => Err(e.to_string()),
            };
            if *sb_stats_seq.peek() == seq {
                sb_stats.set(Some(res));
                sb_stats_loading.set(false);
            }
        });
    });

    let signed_in = *auth.signed_in.read();
    let saved_accounts = (auth.accounts)();
    let active_account_id = (auth.active_account_id)();
    let ui_lang = s.ui_language.clone();

    let speed_str = format!("{:.2}", s.default_speed);

    rsx! {
        h1 { style: "font-size: 20px; font-weight: 700; margin-bottom: 14px;", {crate::i18n::tr(&ui_lang, "Settings")} }

        div { class: "settings-group",
            h3 { {crate::i18n::tr(&ui_lang, "Accounts")} }
            if saved_accounts.is_empty() && !signed_in {
                div { class: "setting-row",
                    span { {crate::i18n::tr(&ui_lang, "Not signed in")} }
                    button {
                        class: "btn btn-primary",
                        onclick: move |_| auth.open_add_account(),
                        {crate::i18n::tr(&ui_lang, "Sign in")}
                    }
                }
            } else {
                div { class: "setting-row",
                    div { class: "account-list",
                        for acc in saved_accounts.iter().cloned() {
                            {
                                let acc_id = acc.id.clone();
                                let is_active = active_account_id.as_deref() == Some(acc_id.as_str());
                                let (disp_name, disp_sub, disp_av, disp_init) =
                                    crate::account_ops::saved_account_display(&acc);
                                let ctx_sw = ctx.clone();
                                let ctx_out = ctx.clone();
                                rsx! {
                                    div { class: if is_active { "account-row active" } else { "account-row" },
                                        div { class: "row-gap", style: "min-width: 0;",
                                            if let Some(av) = &disp_av {
                                                img { class: "avatar-sm", src: "{av}" }
                                            } else {
                                                div {
                                                    class: "avatar-btn",
                                                    style: "flex-shrink: 0;",
                                                    "{disp_init}"
                                                }
                                            }
                                            div { style: "min-width: 0;",
                                                div { class: "row-gap", style: "gap: 6px;",
                                                    span { style: "font-weight: 600;", "{disp_name}" }
                                                    if is_active {
                                                        span { class: "account-badge",
                                                            {crate::i18n::tr(&ui_lang, "Current")}
                                                        }
                                                    }
                                                }
                                                if let Some(sub) = &disp_sub {
                                                    div { class: "card-sub", "{sub}" }
                                                }
                                            }
                                        }
                                        div { class: "row-gap",
                                            if is_active {
                                                button {
                                                    class: "btn",
                                                    onclick: move |_| auth.open_connect_method(),
                                                    {crate::i18n::tr(&ui_lang, "Manage Account")}
                                                }
                                            } else {
                                                button {
                                                    class: "btn btn-primary",
                                                    disabled: signing_out(),
                                                    onclick: {
                                                        let id = acc_id.clone();
                                                        move |_| {
                                                            let ctx_sw = ctx_sw.clone();
                                                            let id = id.clone();
                                                            spawn(async move {
                                                                let _ = crate::account_ops::switch_to_account(
                                                                    &ctx_sw,
                                                                    auth,
                                                                    nav,
                                                                    &id,
                                                                )
                                                                .await;
                                                            });
                                                        }
                                                    },
                                                    {crate::i18n::tr(&ui_lang, "Switch")}
                                                }
                                            }
                                            button {
                                                class: "btn",
                                                disabled: signing_out(),
                                                onclick: {
                                                    let id = acc_id.clone();
                                                    move |_| {
                                                        signing_out.set(true);
                                                        let ctx_out = ctx_out.clone();
                                                        let id = id.clone();
                                                        spawn(async move {
                                                            crate::account_ops::sign_out_account(&ctx_out, auth, nav, &id)
                                                                .await;
                                                            signing_out.set(false);
                                                        });
                                                    }
                                                },
                                                {crate::i18n::tr(&ui_lang, "Sign out")}
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "setting-row",
                    div { class: "row-gap",
                        button {
                            class: "btn btn-primary",
                            onclick: move |_| auth.open_add_account(),
                            IconPlus { size: 15 }
                            span { {crate::i18n::tr(&ui_lang, "Add account")} }
                        }
                        if saved_accounts.len() > 1 {
                            button {
                                class: "btn",
                                disabled: signing_out(),
                                onclick: {
                                    let ctx_out = ctx.clone();
                                    move |_| {
                                        signing_out.set(true);
                                        let ctx_out = ctx_out.clone();
                                        spawn(async move {
                                            crate::account_ops::sign_out_all_accounts(&ctx_out, auth, nav).await;
                                            signing_out.set(false);
                                        });
                                    }
                                },
                                {crate::i18n::tr(&ui_lang, "Sign out all")}
                            }
                        }
                    }
                }
            }
        }

        div { class: "settings-group",
            h3 { {crate::i18n::tr(&ui_lang, "Appearance & Region")} }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Theme")} }
                select {
                    class: "select-ctrl",
                    value: "{s.theme}",
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let val = e.value();
                            let next = ctx.apply_settings(|st| st.theme = val);
                            nav.settings.set(next);
                        }
                    },
                    option { value: "dark", selected: s.theme == "dark", {crate::i18n::tr(&ui_lang, "Dark")} }
                    option { value: "light", selected: s.theme == "light", {crate::i18n::tr(&ui_lang, "Light")} }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "UI scale")} }
                select {
                    class: "select-ctrl",
                    value: "{s.ui_scale}",
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let val = e.value().parse::<u16>().unwrap_or(0);
                            let next = ctx.apply_settings(|st| st.ui_scale = val);
                            nav.settings.set(next);
                        }
                    },
                    option { value: "0", selected: s.ui_scale == 0, {crate::i18n::tr(&ui_lang, "Auto (Responsive)")} }
                    for pct in [75u16, 85, 90, 100, 110, 125, 140, 150] {
                        option {
                            value: "{pct}",
                            selected: s.ui_scale == pct,
                            "{pct}%"
                        }
                    }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Region")} }
                select {
                    class: "select-ctrl",
                    value: "{s.region}",
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let val = e.value();
                            let next = ctx.apply_settings(|st| st.region = val);
                            ctx.store.clear_caches();
                            nav.settings.set(next);
                            nav.bump_home_refresh();
                        }
                    },
                    for &(code, label) in yt_core::WORLD_REGIONS {
                        if code == yt_core::REGION_ALL {
                            option {
                                value: "{code}",
                                selected: s.region == code,
                                {crate::i18n::tr(&ui_lang, "All regions (Global)")}
                            }
                        } else {
                            option {
                                value: "{code}",
                                selected: s.region == code,
                                "{code} — {label}"
                            }
                        }
                    }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Interface language")} }
                select {
                    class: "select-ctrl",
                    value: "{s.ui_language}",
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let val = e.value();
                            let next = ctx.apply_settings(|st| st.ui_language = val);
                            nav.settings.set(next);
                        }
                    },
                    option { value: "en", selected: s.ui_language == "en", "English" }
                    option { value: "vi", selected: s.ui_language == "vi", "Tiếng Việt" }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Content language")} }
                select {
                    class: "select-ctrl",
                    value: "{s.language}",
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let val = e.value();
                            let next = ctx.apply_settings(|st| st.language = val);
                            ctx.store.clear_caches();
                            nav.settings.set(next);
                            nav.bump_home_refresh();
                        }
                    },
                    for (code, label) in [
                        ("en", "English"),
                        ("vi", "Tiếng Việt"),
                        ("ja", "日本語"),
                        ("ko", "한국어"),
                        ("zh-CN", "中文 (简体)"),
                        ("zh-TW", "中文 (繁體)"),
                        ("de", "Deutsch"),
                        ("fr", "Français"),
                        ("es", "Español"),
                        ("pt", "Português"),
                        ("ru", "Русский"),
                        ("th", "ไทย"),
                        ("id", "Bahasa Indonesia"),
                    ] {
                        option { value: "{code}", selected: s.language == code, "{label}" }
                    }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Hide Shorts")} }
                input {
                    r#type: "checkbox",
                    checked: s.hide_shorts,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.hide_shorts = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Infinite scroll")} }
                input {
                    r#type: "checkbox",
                    checked: s.infinite_scroll,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.infinite_scroll = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
        }

        div { class: "settings-group",
            h3 { {crate::i18n::tr(&ui_lang, "Playback")} }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Default quality")} }
                select {
                    class: "select-ctrl",
                    value: "{s.default_quality}",
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            if let Ok(q) = e.value().parse::<u32>() {
                                let next = ctx.apply_settings(|st| st.default_quality = q);
                                nav.settings.set(next);
                            }
                        }
                    },
                    option { value: "0", selected: s.default_quality == 0, {crate::i18n::tr(&ui_lang, "Auto / Best")} }
                    for q in [4320u32, 2160, 1440, 1080, 720, 480, 360, 240, 144] {
                        option { value: "{q}", selected: s.default_quality == q, "{q}p" }
                    }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Preferred codec")} }
                select {
                    class: "select-ctrl",
                    value: "{s.codec_pref}",
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let val = e.value();
                            let next = ctx.apply_settings(|st| st.codec_pref = val);
                            nav.settings.set(next);
                        }
                    },
                    option { value: "vp9", selected: s.codec_pref == "vp9", "VP9" }
                    option { value: "h264", selected: s.codec_pref == "h264", "H.264" }
                    option { value: "av1", selected: s.codec_pref == "av1", "AV1" }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Default playback speed")} }
                select {
                    class: "select-ctrl",
                    value: "{speed_str}",
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            if let Ok(sp) = e.value().parse::<f64>() {
                                let next = ctx.apply_settings(|st| st.default_speed = sp);
                                nav.settings.set(next);
                            }
                        }
                    },
                    for (val, label) in [
                        ("0.25", "0.25x"),
                        ("0.50", "0.5x"),
                        ("0.75", "0.75x"),
                        ("1.00", "Normal (1x)"),
                        ("1.25", "1.25x"),
                        ("1.50", "1.5x"),
                        ("1.75", "1.75x"),
                        ("2.00", "2x"),
                        ("2.50", "2.5x"),
                        ("3.00", "3x"),
                    ] {
                        option { value: "{val}", selected: speed_str == val, {crate::i18n::tr(&ui_lang, label)} }
                    }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Auto-enable captions")} }
                input {
                    r#type: "checkbox",
                    checked: s.captions_enabled,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.captions_enabled = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Preferred caption language")} }
                select {
                    class: "select-ctrl",
                    value: "{s.captions_lang}",
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let val = e.value();
                            let next = ctx.apply_settings(|st| st.captions_lang = val);
                            nav.settings.set(next);
                        }
                    },
                    for (code, label) in [
                        ("en", "English"),
                        ("vi", "Tiếng Việt"),
                        ("ja", "日本語"),
                        ("de", "Deutsch"),
                        ("fr", "Français"),
                        ("es", "Español"),
                    ] {
                        option { value: "{code}", selected: s.captions_lang == code, "{label}" }
                    }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Caption font size")} }
                select {
                    class: "select-ctrl",
                    value: "{s.caption_font_size}",
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            if let Ok(sz) = e.value().parse::<u32>() {
                                let next = ctx.apply_settings(|st| st.caption_font_size = sz);
                                nav.settings.set(next);
                            }
                        }
                    },
                    for sz in [75u32, 100, 125, 150, 175, 200] {
                        option { value: "{sz}", selected: s.caption_font_size == sz, "{sz}%" }
                    }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Caption background opacity")} }
                select {
                    class: "select-ctrl",
                    value: "{s.caption_bg_opacity}",
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            if let Ok(op) = e.value().parse::<u32>() {
                                let next = ctx.apply_settings(|st| st.caption_bg_opacity = op);
                                nav.settings.set(next);
                            }
                        }
                    },
                    for op in [0u32, 25, 50, 75, 100] {
                        option { value: "{op}", selected: s.caption_bg_opacity == op, "{op}%" }
                    }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Ambient mode")} }
                input {
                    r#type: "checkbox",
                    checked: s.ambient_mode,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.ambient_mode = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Autoplay next video")} }
                input {
                    r#type: "checkbox",
                    checked: s.autoplay_next,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.autoplay_next = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Auto-advance Shorts")} }
                input {
                    r#type: "checkbox",
                    checked: s.shorts_autoadvance,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.shorts_autoadvance = checked);
                            nav.settings.set(next);
                            if player.active.peek().as_ref().is_some_and(|a| a.video.is_short) {
                                player.loop_playback.set(!checked);
                            }
                        }
                    },
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Resume playback position")} }
                input {
                    r#type: "checkbox",
                    checked: s.resume_playback,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.resume_playback = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Prefer original audio track")} }
                input {
                    r#type: "checkbox",
                    checked: s.original_audio,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.original_audio = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Default volume")} }
                div { class: "row-gap",
                    input {
                        r#type: "range",
                        min: "0",
                        max: "100",
                        value: "{s.volume.round() as i64}",
                        oninput: move |e| {
                            if let Ok(v) = e.value().parse::<f64>() {
                                let clamped = v.clamp(0.0, 100.0);
                                player.volume.set((clamped / 100.0).clamp(0.0, 1.0));
                            }
                        },
                        onchange: {
                            let ctx = ctx.clone();
                            move |e| {
                                if let Ok(v) = e.value().parse::<f64>() {
                                    let clamped = v.clamp(0.0, 100.0);
                                    player.volume.set((clamped / 100.0).clamp(0.0, 1.0));
                                    let next = ctx.apply_settings(|st| st.volume = clamped);
                                    nav.settings.set(next);
                                }
                            }
                        },
                    }
                    span {
                        style: "min-width: 40px; text-align: right; font-variant-numeric: tabular-nums;",
                        "{s.volume.round() as i64}%"
                    }
                }
            }
            if cfg!(feature = "desktop") {
                div { class: "setting-row",
                    span { {crate::i18n::tr(&ui_lang, "Theater mode default")} }
                    input {
                        r#type: "checkbox",
                        checked: s.theater_mode,
                        onchange: {
                            let ctx = ctx.clone();
                            move |e| {
                                let checked = e.checked();
                                let next = ctx.apply_settings(|st| st.theater_mode = checked);
                                nav.settings.set(next);
                                player.theater.set(checked);
                            }
                        },
                    }
                }
            }
        }

        div { class: "settings-group",
            h3 { {crate::i18n::tr(&ui_lang, "SponsorBlock & Enhancements")} }
            div { class: "setting-row",
                span { "SponsorBlock" }
                input {
                    r#type: "checkbox",
                    checked: s.sponsorblock,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.sponsorblock = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "SponsorBlock server")} }
                div { class: "row-gap",
                    input {
                        class: "text-input",
                        value: "{sb_server_draft()}",
                        oninput: move |e| {
                            sb_server_draft.set(e.value());
                            sb_status.set(None);
                        },
                    }
                    button {
                        class: "btn",
                        onclick: {
                            let ctx = ctx.clone();
                            let saved_lbl = crate::i18n::tr(&ui_lang, "Saved").to_string();
                            move |_| {
                                let val = sb_server_draft().trim().to_string();
                                match validate_http_url(&val) {
                                    Ok(()) => {
                                        let next = ctx.apply_settings(|st| st.sponsorblock_server = val);
                                        nav.settings.set(next);
                                        sb_status.set(Some((false, saved_lbl.clone())));
                                    }
                                    Err(err) => {
                                        sb_status.set(Some((true, err.into())));
                                    }
                                }
                            }
                        },
                        IconCheck { size: 15 }
                        span { {crate::i18n::tr(&ui_lang, "Save")} }
                    }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "SponsorBlock user ID")} }
                div { class: "row-gap",
                    input {
                        class: "text-input",
                        value: "{sb_uid_draft()}",
                        placeholder: crate::i18n::tr(&ui_lang, "Optional SponsorBlock user ID"),
                        oninput: move |e| {
                            sb_uid_draft.set(e.value());
                            sb_status.set(None);
                        },
                    }
                    button {
                        class: "btn",
                        onclick: {
                            let ctx = ctx.clone();
                            let saved_lbl = crate::i18n::tr(&ui_lang, "Saved").to_string();
                            move |_| {
                                let val = sb_uid_draft().trim().to_string();
                                let next = ctx.apply_settings(|st| st.sb_user_id = val);
                                sb_uid_draft.set(next.sb_user_id.clone());
                                nav.settings.set(next);
                                sb_status.set(Some((false, saved_lbl.clone())));
                            }
                        },
                        IconCheck { size: 15 }
                        span { {crate::i18n::tr(&ui_lang, "Save")} }
                    }
                }
            }
            if s.sponsorblock {
                div { class: "setting-row",
                    span { {crate::i18n::tr(&ui_lang, "SponsorBlock time saved")} }
                    div { class: "row-gap",
                        if sb_stats_loading() {
                            span { class: "card-sub", {crate::i18n::tr(&ui_lang, "Loading...")} }
                        } else {
                            match sb_stats() {
                                Some(Ok((segments, views, minutes_saved))) => rsx! {
                                    span { class: "card-sub",
                                        {format!(
                                            "{} · {} {} · {} {}",
                                            yt_services::format_saved_minutes(minutes_saved),
                                            segments,
                                            crate::i18n::tr(&ui_lang, "segments"),
                                            views,
                                            crate::i18n::tr(&ui_lang, "skips")
                                        )}
                                    }
                                },
                                Some(Err(err)) => rsx! {
                                    span { class: "card-sub", style: "color: var(--err-text);", "{err}" }
                                },
                                None => rsx! {
                                    span { class: "card-sub", {yt_services::format_saved_minutes(0.0)} }
                                },
                            }
                        }
                        button {
                            class: "btn",
                            style: "padding: 4px 10px; font-size: 12px;",
                            disabled: sb_stats_loading(),
                            onclick: move |_| {
                                let n = *sb_stats_reload.peek() + 1;
                                sb_stats_reload.set(n);
                            },
                            IconRefresh { size: 14 }
                            span { {crate::i18n::tr(&ui_lang, "Refresh")} }
                        }
                    }
                }
            }
            if let Some((is_err, msg)) = sb_status() {
                div {
                    class: if is_err { "status-box status-err" } else { "status-box" },
                    style: "padding: 6px 10px; margin: 4px 0 8px;",
                    "{msg}"
                }
            }
            if s.sponsorblock {
                for (cat, label, _) in SB_CATEGORIES.iter() {
                    {
                        let cat_key = (*cat).to_string();
                        let cur_act = s
                            .sb_actions
                            .get(*cat)
                            .map(String::as_str)
                            .unwrap_or("show")
                            .to_string();
                        let ctx = ctx.clone();
                        rsx! {
                            div { class: "setting-row", key: "sb-{cat_key}",
                                span { {sb_category_label(&ui_lang, cat, label)} }
                                select {
                                    class: "select-ctrl",
                                    value: "{cur_act}",
                                    onchange: move |e| {
                                        let val = e.value();
                                        let k = cat_key.clone();
                                        let next = ctx.apply_settings(move |st| {
                                            st.sb_actions.insert(k, val);
                                        });
                                        nav.settings.set(next);
                                    },
                                    option { value: "skip", selected: cur_act == "skip", {crate::i18n::tr(&ui_lang, "Skip")} }
                                    option { value: "mute", selected: cur_act == "mute", {crate::i18n::tr(&ui_lang, "Mute")} }
                                    option { value: "show", selected: cur_act == "show", {crate::i18n::tr(&ui_lang, "Show on seekbar")} }
                                    option { value: "off", selected: cur_act == "off", {crate::i18n::tr(&ui_lang, "Off")} }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "DeArrow titles")} }
                input {
                    r#type: "checkbox",
                    checked: s.dearrow_titles,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.dearrow_titles = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "DeArrow thumbnails")} }
                input {
                    r#type: "checkbox",
                    checked: s.dearrow_thumbnails,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.dearrow_thumbnails = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Return YouTube Dislike")} }
                input {
                    r#type: "checkbox",
                    checked: s.ryd,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.ryd = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
        }

        div { class: "settings-group",
            h3 { {crate::i18n::tr(&ui_lang, "Network & Privacy")} }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Save watch history")} }
                input {
                    r#type: "checkbox",
                    checked: s.history_enabled,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.history_enabled = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "History retention")} }
                select {
                    class: "select-ctrl",
                    value: "{s.history_max_days}",
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            if let Ok(days) = e.value().parse::<u32>() {
                                let next = ctx.apply_settings(|st| st.history_max_days = days);
                                nav.settings.set(next);
                                if days > 0 {
                                    ctx.store.prune_history_older_than(days);
                                }
                            }
                        }
                    },
                    option { value: "0", selected: s.history_max_days == 0, {crate::i18n::tr(&ui_lang, "Unlimited")} }
                    option { value: "30", selected: s.history_max_days == 30, {crate::i18n::tr(&ui_lang, "30 days")} }
                    option { value: "90", selected: s.history_max_days == 90, {crate::i18n::tr(&ui_lang, "90 days")} }
                    option { value: "365", selected: s.history_max_days == 365, {crate::i18n::tr(&ui_lang, "365 days")} }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Save search history")} }
                input {
                    r#type: "checkbox",
                    checked: s.search_history_enabled,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.search_history_enabled = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "IPv4 only")} }
                input {
                    r#type: "checkbox",
                    checked: s.ipv4_only,
                    onchange: {
                        let ctx = ctx.clone();
                        move |e| {
                            let checked = e.checked();
                            let next = ctx.apply_settings(|st| st.ipv4_only = checked);
                            nav.settings.set(next);
                        }
                    },
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Network proxy URL")} }
                div { class: "row-gap",
                    input {
                        class: "text-input",
                        placeholder: "http://127.0.0.1:8080",
                        value: "{proxy_draft()}",
                        oninput: move |e| {
                            proxy_draft.set(e.value());
                            network_status.set(None);
                        },
                    }
                    button {
                        class: "btn",
                        onclick: {
                            let ctx = ctx.clone();
                            let saved_lbl = crate::i18n::tr(&ui_lang, "Saved").to_string();
                            move |_| {
                                let val = proxy_draft().trim().to_string();
                                match validate_proxy_url(&val) {
                                    Ok(()) => {
                                        let next = ctx.apply_settings(|st| st.proxy = val);
                                        nav.settings.set(next);
                                        network_status.set(Some((false, saved_lbl.clone())));
                                    }
                                    Err(err) => {
                                        network_status.set(Some((true, err.into())));
                                    }
                                }
                            }
                        },
                        IconCheck { size: 15 }
                        span { {crate::i18n::tr(&ui_lang, "Apply")} }
                    }
                }
            }
            if let Some((is_err, msg)) = network_status() {
                div {
                    class: if is_err { "status-box status-err" } else { "status-box" },
                    style: "padding: 6px 10px; margin-top: 6px;",
                    "{msg}"
                }
            }
        }

        if cfg!(feature = "desktop") {
            div { class: "settings-group",
                h3 { {crate::i18n::tr(&ui_lang, "Desktop & System")} }
                div { class: "setting-row",
                    span { {crate::i18n::tr(&ui_lang, "Minimize to system tray on close")} }
                    input {
                        r#type: "checkbox",
                        checked: s.minimize_to_tray,
                        onchange: {
                            let ctx = ctx.clone();
                            move |e| {
                                let checked = e.checked();
                                let next = ctx.apply_settings(|st| st.minimize_to_tray = checked);
                                nav.settings.set(next);
                            }
                        },
                    }
                }
            }
        }

        div { class: "settings-group",
            h3 { {crate::i18n::tr(&ui_lang, "Updates")} }
            {
                let checking_upd = (update.checking)();
                let downloading_upd = (update.downloading)();
                let avail_upd = (update.available)();
                let prog_upd = (update.progress)();
                let err_upd = (update.error)();
                let status_upd = (update.status_message)();
                let last_chk = (update.last_checked)();
                let cur_ver = format!("v{}", yt_services::CURRENT_VERSION);
                rsx! {
                    div { class: "setting-row",
                        div {
                            div { style: "font-weight: 600;",
                                {crate::i18n::tr(&ui_lang, "Current version")}
                                ": {cur_ver}"
                            }
                            if let Some(rel) = &avail_upd {
                                div { class: "card-sub", style: "color: var(--info);",
                                    {crate::i18n::tr(&ui_lang, "Update available")}
                                    ": v{rel.version}"
                                }
                            } else if err_upd.is_none()
                                && let Some(t) = &last_chk
                            {
                                div { class: "card-sub",
                                    {crate::i18n::tr(&ui_lang, "Up to date")}
                                    " · "
                                    {crate::i18n::tr(&ui_lang, "Last checked")}
                                    " {t}"
                                }
                            } else if checking_upd {
                                div { class: "card-sub", {crate::i18n::tr(&ui_lang, "Checking...")} }
                            }
                        }
                        button {
                            class: "btn",
                            disabled: checking_upd || downloading_upd,
                            onclick: {
                                let ctx_chk = ctx.clone();
                                move |_| crate::ui::update_banner::check_updates_now(ctx_chk.clone(), update, true)
                            },
                            IconRefresh { size: 15 }
                            span {
                                {if checking_upd { crate::i18n::tr(&ui_lang, "Checking...") } else { crate::i18n::tr(&ui_lang, "Check for updates") }}
                            }
                        }
                    }
                    div { class: "setting-row",
                        span { {crate::i18n::tr(&ui_lang, "Automatically check for updates")} }
                        input {
                            r#type: "checkbox",
                            checked: s.auto_check_updates,
                            onchange: {
                                let ctx_auto = ctx.clone();
                                move |e| {
                                    let checked = e.checked();
                                    let next = ctx_auto.apply_settings(|st| st.auto_check_updates = checked);
                                    nav.settings.set(next);
                                }
                            },
                        }
                    }
                    if let Some(rel) = avail_upd {
                        {
                            let pct = prog_upd
                                .as_ref()
                                .and_then(|p| p.total_bytes.filter(|&t| t > 0).map(|t| ((p.downloaded_bytes * 100) / t).min(100)));
                            let btn_lbl = if downloading_upd {
                                prog_upd
                                    .as_ref()
                                    .map(|p| crate::ui::update_banner::format_progress_text(&ui_lang, p))
                                    .unwrap_or_else(|| crate::i18n::tr(&ui_lang, "Downloading...").to_string())
                            } else if rel.asset_url.is_some() {
                                crate::i18n::tr(&ui_lang, "Download & install").to_string()
                            } else {
                                crate::i18n::tr(&ui_lang, "Open release page").to_string()
                            };
                            let rel_url = rel.html_url.clone();
                            rsx! {
                                div { class: "setting-row", style: "flex-direction: column; align-items: stretch; gap: 8px;",
                                    div { class: "row-gap", style: "justify-content: space-between; width: 100%;",
                                        span { style: "font-weight: 600;", "v{rel.version}" }
                                        div { class: "row-gap",
                                            button {
                                                class: "btn btn-primary",
                                                disabled: downloading_upd,
                                                onclick: {
                                                    let ctx_dl = ctx.clone();
                                                    let rel_dl = rel.clone();
                                                    let lang_dl = ui_lang.clone();
                                                    move |_| crate::ui::update_banner::trigger_install_update(
                                                        ctx_dl.clone(),
                                                        update,
                                                        rel_dl.clone(),
                                                        lang_dl.clone(),
                                                    )
                                                },
                                                IconDownload { size: 15 }
                                                span { "{btn_lbl}" }
                                            }
                                            button {
                                                class: "btn",
                                                onclick: move |_| crate::ui::shell::open_external_url(&rel_url),
                                                IconExternalLink { size: 15 }
                                                span { {crate::i18n::tr(&ui_lang, "Release notes")} }
                                            }
                                        }
                                    }
                                    if downloading_upd && pct.is_some() {
                                        div { class: "update-progress",
                                            div {
                                                class: "update-progress-bar",
                                                style: format!("width: {}%;", pct.unwrap_or(0)),
                                            }
                                        }
                                    }
                                    if !rel.body.trim().is_empty() {
                                        div {
                                            class: "desc-box",
                                            style: "max-height: 140px; overflow-y: auto; white-space: pre-wrap; font-size: 12px; padding: 8px 10px;",
                                            "{rel.body}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(msg) = status_upd {
                        div { class: "status-box", style: "padding: 6px 10px; margin-top: 6px;", "{msg}" }
                    }
                    if let Some(err) = err_upd {
                        div { class: "status-box status-err", style: "padding: 6px 10px; margin-top: 6px;", "{err}" }
                    }
                }
            }
        }

        div { class: "settings-group",
            h3 { {crate::i18n::tr(&ui_lang, "Storage & Reset")} }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Local search history")} }
                button {
                    class: "btn",
                    onclick: {
                        let store = ctx.store.clone();
                        let cleared_msg = crate::i18n::tr(&ui_lang, "Search history cleared").to_string();
                        move |_| {
                            store.search_history_clear();
                            storage_status.set(Some((false, cleared_msg.clone())));
                        }
                    },
                    IconTrash { size: 15 }
                    span { {crate::i18n::tr(&ui_lang, "Clear search history")} }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Cached feeds & stream URLs")} }
                button {
                    class: "btn",
                    onclick: {
                        let ctx = ctx.clone();
                        let cleared_msg = crate::i18n::tr(&ui_lang, "Cache cleared").to_string();
                        move |_| {
                            ctx.store.clear_caches();
                            ctx.yt.clear_stream_cache();
                            storage_status.set(Some((false, cleared_msg.clone())));
                        }
                    },
                    IconTrash { size: 15 }
                    span { {crate::i18n::tr(&ui_lang, "Clear cache")} }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Reset preferences")} }
                if confirm_reset() {
                    div { class: "confirm-inline",
                        span { style: "font-size: 13px;", {crate::i18n::tr(&ui_lang, "Reset all settings?")} }
                        button {
                            class: "btn btn-accent",
                            onclick: {
                                let ctx = ctx.clone();
                                let reset_msg = crate::i18n::tr(&ui_lang, "Settings reset to defaults").to_string();
                                move |_| {
                                    let defaults = Settings::default();
                                    let next = ctx.apply_settings(|st| *st = defaults);
                                    proxy_draft.set(next.proxy.clone());
                                    sb_server_draft.set(next.sponsorblock_server.clone());
                                    sb_uid_draft.set(next.sb_user_id.clone());
                                    player.theater.set(next.theater_mode);
                                    player.volume.set((next.volume / 100.0).clamp(0.0, 1.0));
                                    player.playback_rate.set(next.default_speed);
                                    nav.settings.set(next);
                                    confirm_reset.set(false);
                                    storage_status.set(Some((false, reset_msg.clone())));
                                }
                            },
                            {crate::i18n::tr(&ui_lang, "Confirm")}
                        }
                        button {
                            class: "btn",
                            onclick: move |_| confirm_reset.set(false),
                            {crate::i18n::tr(&ui_lang, "Cancel")}
                        }
                    }
                } else {
                    button {
                        class: "btn",
                        onclick: move |_| confirm_reset.set(true),
                        IconRefresh { size: 15 }
                        span { {crate::i18n::tr(&ui_lang, "Reset settings to defaults")} }
                    }
                }
            }
            if let Some((is_err, msg)) = storage_status() {
                div {
                    class: if is_err { "status-box status-err" } else { "status-box" },
                    style: "padding: 6px 10px; margin-top: 6px;",
                    "{msg}"
                }
            }
        }

        div { class: "settings-group",
            h3 { {crate::i18n::tr(&ui_lang, "Import & Export")} }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Import data")} }
                div { class: "row-gap",
                    label {
                        r#for: "yt-import-file",
                        class: "btn",
                        style: "cursor: pointer;",
                        IconFolder { size: 15 }
                        span { {crate::i18n::tr(&ui_lang, "Choose backup file...")} }
                    }
                    input {
                        id: "yt-import-file",
                        style: "display: none;",
                        r#type: "file",
                        accept: if cfg!(target_os = "android") { "*/*" } else { ".json,.csv,.opml,.xml,.db" },
                        onchange: {
                            let ctx = ctx.clone();
                            move |_| {
                                let ctx = ctx.clone();
                                import_status.set(None);
                                spawn(async move {
                                    let mut eval = document::eval(
                                        r#"
                                        const el = document.getElementById('yt-import-file');
                                        const f = el && el.files && el.files[0];
                                        if (!f) {
                                            dioxus.send({ ok: false, error: 'No file selected' });
                                            return;
                                        }
                                        try {
                                            const text = await f.text();
                                            dioxus.send({ ok: true, text });
                                        } catch (err) {
                                            dioxus.send({ ok: false, error: String(err) });
                                        } finally {
                                            el.value = '';
                                        }
                                        "#,
                                    );
                                    if let Ok(val) = eval.recv::<serde_json::Value>().await {
                                        if val.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                                            let text = val.get("text").and_then(|v| v.as_str()).unwrap_or("");
                                            match portability::import_bytes(&ctx.store, text.as_bytes()) {
                                                Ok(rep) => {
                                                    apply_synced_state(
                                                        &ctx,
                                                        auth,
                                                        nav,
                                                        player,
                                                        (proxy_draft, sb_server_draft, sb_uid_draft),
                                                        false,
                                                    );
                                                    import_status.set(Some((false, rep.to_string())));
                                                }
                                                Err(e) => {
                                                    import_status.set(Some((true, format!("Import failed: {e}"))));
                                                }
                                            }
                                        } else {
                                            let err = val
                                                .get("error")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("Failed to read file");
                                            import_status.set(Some((true, err.to_string())));
                                        }
                                    }
                                });
                            }
                        },
                    }
                }
            }
            div { class: "setting-row",
                span { {crate::i18n::tr(&ui_lang, "Export data")} }
                div { class: "row-gap",
                    button {
                        class: "btn",
                        onclick: {
                            let store = ctx.store.clone();
                            let saved_lbl = crate::i18n::tr(&ui_lang, "Saved").to_string();
                            move |_| match portability::export_backup_json(&store)
                                .map_err(|e| e.to_string())
                                .and_then(|json| store.export_to_file("yt-backup.json", json.as_bytes()))
                            {
                                Ok(path) => {
                                    if cfg!(target_os = "android") {
                                        last_export_path.set(Some(path.clone()));
                                    }
                                    import_status.set(Some((false, format!("{saved_lbl}: {}", path.display()))));
                                }
                                Err(e) => import_status.set(Some((true, e))),
                            }
                        },
                        IconDownload { size: 15 }
                        span { {crate::i18n::tr(&ui_lang, "Full Backup")} }
                    }
                    button {
                        class: "btn",
                        onclick: {
                            let store = ctx.store.clone();
                            let saved_lbl = crate::i18n::tr(&ui_lang, "Saved").to_string();
                            move |_| {
                                let csv = portability::export_subscriptions_csv(&store);
                                match store.export_to_file("subscriptions.csv", csv.as_bytes()) {
                                    Ok(path) => {
                                        #[cfg(target_os = "android")]
                                        last_export_path.set(Some(path.clone()));
                                        import_status.set(Some((false, format!("{saved_lbl}: {}", path.display()))));
                                    }
                                    Err(e) => import_status.set(Some((true, e))),
                                }
                            }
                        },
                        IconDownload { size: 15 }
                        span { {crate::i18n::tr(&ui_lang, "Subscriptions CSV")} }
                    }
                    button {
                        class: "btn",
                        onclick: {
                            let store = ctx.store.clone();
                            let saved_lbl = crate::i18n::tr(&ui_lang, "Saved").to_string();
                            move |_| {
                                let opml = portability::export_subscriptions_opml(&store);
                                match store.export_to_file("subscriptions.opml", opml.as_bytes()) {
                                    Ok(path) => {
                                        #[cfg(target_os = "android")]
                                        last_export_path.set(Some(path.clone()));
                                        import_status.set(Some((false, format!("{saved_lbl}: {}", path.display()))));
                                    }
                                    Err(e) => import_status.set(Some((true, e))),
                                }
                            }
                        },
                        IconDownload { size: 15 }
                        span { {crate::i18n::tr(&ui_lang, "Subscriptions OPML")} }
                    }
                    button {
                        class: "btn",
                        onclick: {
                            let store = ctx.store.clone();
                            let saved_lbl = crate::i18n::tr(&ui_lang, "Saved").to_string();
                            move |_| match portability::export_subscriptions_newpipe_json(&store)
                                .map_err(|e| e.to_string())
                                .and_then(|json| store.export_to_file("newpipe-subscriptions.json", json.as_bytes()))
                            {
                                Ok(path) => {
                                    if cfg!(target_os = "android") {
                                        last_export_path.set(Some(path.clone()));
                                    }
                                    import_status.set(Some((false, format!("{saved_lbl}: {}", path.display()))));
                                }
                                Err(e) => import_status.set(Some((true, e))),
                            }
                        },
                        IconDownload { size: 15 }
                        span { {crate::i18n::tr(&ui_lang, "NewPipe JSON")} }
                    }
                    if !cfg!(any(target_os = "android", target_os = "ios")) {
                        button {
                            class: "btn",
                            onclick: {
                                let exports_dir = ctx.store.exports_dir();
                                move |_| open_folder(&exports_dir)
                            },
                            IconFolder { size: 15 }
                            span { {crate::i18n::tr(&ui_lang, "Open exports folder")} }
                        }
                    }
                    if cfg!(target_os = "android") {
                        if let Some(exp_path) = last_export_path() {
                            button {
                                class: "btn",
                                onclick: move |_| {
                                    share_exported_file(&exp_path, "application/json");
                                },
                                IconShare { size: 15 }
                                span { {crate::i18n::tr(&ui_lang, "Share last export")} }
                            }
                        }
                    }
                }
            }
            if let Some((is_err, msg)) = import_status() {
                div {
                    class: if is_err { "status-box status-err" } else { "status-box" },
                    style: "padding: 8px 12px; margin-top: 8px;",
                    "{msg}"
                }
            }
        }

        div { class: "settings-group",
            h3 { {crate::i18n::tr(&ui_lang, "Sync Devices (Desktop ↔ Mobile)")} }
            div { class: "setting-row", style: "flex-direction: column; align-items: stretch;",
                div { class: "row-gap", style: "justify-content: space-between; width: 100%;",
                    span { style: "font-weight: 600;", {crate::i18n::tr(&ui_lang, "Share from this device")} }
                    div { class: "row-gap",
                        label { class: "row-gap", style: "gap: 6px; cursor: pointer;",
                            input {
                                r#type: "checkbox",
                                checked: lan_host_include_auth(),
                                disabled: lan_host_info().is_some() || lan_host_starting(),
                                onchange: move |e| lan_host_include_auth.set(e.checked()),
                            }
                            span { {crate::i18n::tr(&ui_lang, "Include YouTube sign-in session")} }
                        }
                        if lan_host_info().is_some() {
                            button {
                                class: "btn btn-accent",
                                onclick: {
                                    let host_slot = Arc::clone(&lan_host_slot);
                                    move |_| {
                                        let epoch = *lan_host_epoch.peek() + 1;
                                        lan_host_epoch.set(epoch);
                                        if let Ok(mut guard) = host_slot.lock()
                                            && let Some(mut host) = guard.take()
                                        {
                                            host.stop();
                                        }
                                        lan_host_info.set(None);
                                        lan_host_starting.set(false);
                                    }
                                },
                                IconClose { size: 15 }
                                span { {crate::i18n::tr(&ui_lang, "Stop LAN Sync")} }
                            }
                        } else {
                            button {
                                class: "btn btn-primary",
                                disabled: lan_host_starting(),
                                onclick: {
                                    let ctx_start = ctx.clone();
                                    let host_slot = Arc::clone(&lan_host_slot);
                                    move |_| {
                                        if *lan_host_starting.peek() {
                                            return;
                                        }
                                        let epoch = *lan_host_epoch.peek() + 1;
                                        lan_host_epoch.set(epoch);
                                        lan_host_starting.set(true);
                                        lan_host_status.set(None);
                                        let store = Arc::clone(&ctx_start.store);
                                        let include_auth = *lan_host_include_auth.peek();
                                        let host_slot_inner = Arc::clone(&host_slot);
                                        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(SyncMergeStats, bool)>();
                                        let ctx_rx = ctx_start.clone();
                                        spawn(async move {
                                            while let Some((stats, auth_updated)) = rx.recv().await {
                                                if *lan_host_epoch.peek() != epoch {
                                                    break;
                                                }
                                                apply_synced_state(
                                                    &ctx_rx,
                                                    auth,
                                                    nav,
                                                    player,
                                                    (proxy_draft, sb_server_draft, sb_uid_draft),
                                                    auth_updated,
                                                );
                                                let lang = nav.settings.peek().ui_language.clone();
                                                lan_host_status.set(Some((
                                                    false,
                                                    format_sync_summary(&lang, &stats, auth_updated),
                                                )));
                                            }
                                        });
                                        spawn(async move {
                                            let res = LanSyncHost::start(
                                                store,
                                                include_auth,
                                                Arc::new(move |stats, auth_updated| {
                                                    let _ = tx.send((stats, auth_updated));
                                                }),
                                            )
                                            .await;
                                            if *lan_host_epoch.peek() != epoch {
                                                if let Ok(mut host) = res {
                                                    host.stop();
                                                }
                                                return;
                                            }
                                            match res {
                                                Ok(host) => {
                                                    let info = host.info().clone();
                                                    if let Ok(mut guard) = host_slot_inner.lock() {
                                                        if let Some(mut prev) = guard.take() {
                                                            prev.stop();
                                                        }
                                                        *guard = Some(host);
                                                    }
                                                    lan_host_info.set(Some(info));
                                                }
                                                Err(e) => {
                                                    lan_host_status.set(Some((true, e.to_string())));
                                                }
                                            }
                                            lan_host_starting.set(false);
                                        });
                                    }
                                },
                                IconRefresh { size: 15 }
                                span {
                                    {if lan_host_starting() {
                                        crate::i18n::tr(&ui_lang, "Starting...")
                                    } else {
                                        crate::i18n::tr(&ui_lang, "Start LAN Sync")
                                    }}
                                }
                            }
                        }
                    }
                }
                if let Some(info) = lan_host_info() {
                    div {
                        class: "row-gap",
                        style: "align-items: center; gap: 16px; margin-top: 8px; flex-wrap: wrap;",
                        div {
                            class: "sync-qr-box",
                            style: "width: 176px; height: 176px; padding: 8px; border-radius: 12px; background: #fff; flex-shrink: 0; overflow: hidden;",
                            dangerous_inner_html: "{info.qr_svg}",
                        }
                        div { style: "display: flex; flex-direction: column; gap: 8px; flex: 1; min-width: 220px;",
                            div {
                                div { class: "card-sub", {crate::i18n::tr(&ui_lang, "Sync code")} }
                                div {
                                    style: "font-family: monospace; font-size: 13px; word-break: break-all; user-select: all;",
                                    "{info.sync_uri}"
                                }
                            }
                            div {
                                div { class: "card-sub", {crate::i18n::tr(&ui_lang, "PIN")} }
                                div {
                                    style: "font-family: monospace; font-size: 18px; font-weight: 700; letter-spacing: 0.14em; user-select: all;",
                                    "{info.pin}"
                                }
                            }
                            div { class: "row-gap",
                                button {
                                    class: "btn",
                                    r#type: "button",
                                    onclick: {
                                        let uri = info.sync_uri.clone();
                                        move |_| {
                                            super::copy_to_clipboard(&uri);
                                            let next = *lan_host_copy_seq.peek() + 1;
                                            lan_host_copy_seq.set(next);
                                            lan_host_copied.set(true);
                                            spawn(async move {
                                                tokio::time::sleep(Duration::from_millis(1600)).await;
                                                if *lan_host_copy_seq.peek() == next {
                                                    lan_host_copied.set(false);
                                                }
                                            });
                                        }
                                    },
                                    if lan_host_copied() {
                                        IconCheck { size: 15 }
                                        span { {crate::i18n::tr(&ui_lang, "Copied")} }
                                    } else {
                                        IconCopy { size: 15 }
                                        span { {crate::i18n::tr(&ui_lang, "Copy code")} }
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some((is_err, msg)) = lan_host_status() {
                    div {
                        class: if is_err { "status-box status-err" } else { "status-box" },
                        style: "padding: 8px 12px; margin-top: 6px;",
                        "{msg}"
                    }
                }
            }

            div { class: "setting-row", style: "flex-direction: column; align-items: stretch;",
                span { style: "font-weight: 600;", {crate::i18n::tr(&ui_lang, "Connect to another device")} }
                form {
                    class: "row-gap",
                    style: "width: 100%; flex-wrap: wrap;",
                    onsubmit: {
                        let ctx_sync = ctx.clone();
                        move |e: FormEvent| {
                            e.prevent_default();
                            let target = lan_client_target.peek().trim().to_string();
                            if target.is_empty() || *lan_client_syncing.peek() {
                                return;
                            }
                            let pin_raw = lan_client_pin.peek().trim().to_string();
                            let pin_opt = (!pin_raw.is_empty()).then_some(pin_raw);
                            let include_auth = *lan_client_include_auth.peek();
                            lan_client_syncing.set(true);
                            lan_client_status.set(None);
                            let ctx_run = ctx_sync.clone();
                            spawn(async move {
                                let http = ctx_run.yt.http_client();
                                match lan_sync_exchange(
                                    &http,
                                    &ctx_run.store,
                                    &target,
                                    pin_opt.as_deref(),
                                    include_auth,
                                )
                                .await
                                {
                                    Ok((stats, auth_updated)) => {
                                        apply_synced_state(
                                            &ctx_run,
                                            auth,
                                            nav,
                                            player,
                                            (proxy_draft, sb_server_draft, sb_uid_draft),
                                            auth_updated,
                                        );
                                        let lang = nav.settings.peek().ui_language.clone();
                                        lan_client_status.set(Some((
                                            false,
                                            format_sync_summary(&lang, &stats, auth_updated),
                                        )));
                                    }
                                    Err(e) => {
                                        lan_client_status.set(Some((true, e.to_string())));
                                    }
                                }
                                lan_client_syncing.set(false);
                            });
                        }
                    },
                    input {
                        class: "text-input",
                        style: "flex: 2; min-width: 220px;",
                        placeholder: crate::i18n::tr(&ui_lang, "Enter sync code (yt-sync://... or ip:port)"),
                        value: "{lan_client_target()}",
                        oninput: move |e| {
                            lan_client_target.set(e.value());
                            lan_client_status.set(None);
                        },
                    }
                    input {
                        class: "text-input",
                        style: "width: 140px; min-width: 110px;",
                        maxlength: "12",
                        placeholder: crate::i18n::tr(&ui_lang, "PIN (optional if in code)"),
                        value: "{lan_client_pin()}",
                        oninput: move |e| {
                            lan_client_pin.set(e.value());
                            lan_client_status.set(None);
                        },
                    }
                    button {
                        class: "btn btn-primary",
                        r#type: "submit",
                        disabled: lan_client_syncing() || lan_client_target().trim().is_empty(),
                        IconRefresh { size: 15 }
                        span {
                            {if lan_client_syncing() {
                                crate::i18n::tr(&ui_lang, "Syncing...")
                            } else {
                                crate::i18n::tr(&ui_lang, "Sync Now")
                            }}
                        }
                    }
                }
                label { class: "row-gap", style: "gap: 6px; cursor: pointer;",
                    input {
                        r#type: "checkbox",
                        checked: lan_client_include_auth(),
                        onchange: move |e| lan_client_include_auth.set(e.checked()),
                    }
                    span { {crate::i18n::tr(&ui_lang, "Include / receive YouTube sign-in session")} }
                }
                if let Some((is_err, msg)) = lan_client_status() {
                    div {
                        class: if is_err { "status-box status-err" } else { "status-box" },
                        style: "padding: 8px 12px; margin-top: 6px;",
                        "{msg}"
                    }
                }
            }
        }
    }
}
