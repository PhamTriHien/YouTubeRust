use crate::state::{AppContext, AuthModalMode, AuthState, NavState};
use crate::ui::icons::*;
use dioxus::prelude::*;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use yt_core::{AuthSession, DeviceCode, DevicePollResult};

#[cfg(feature = "desktop")]
fn cleanup_stale_browser_profiles(data_dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if (name_str == "signin-browser" || name_str.starts_with("signin-browser-"))
            && entry.path().is_dir()
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(feature = "desktop")]
fn ephemeral_browser_profile_dir(data_dir: &std::path::Path) -> std::path::PathBuf {
    static PROFILE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
    data_dir.join(format!("signin-browser-{ts}-{seq}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthTab {
    #[cfg(any(feature = "desktop", target_os = "android"))]
    Browser,
    TvCode,
    Cookies,
}

fn default_tab(add_mode: bool, has_web: bool, has_tv: bool) -> AuthTab {
    if !add_mode && has_web && !has_tv {
        return AuthTab::TvCode;
    }
    #[cfg(any(feature = "desktop", target_os = "android"))]
    {
        AuthTab::Browser
    }
    #[cfg(not(any(feature = "desktop", target_os = "android")))]
    {
        AuthTab::TvCode
    }
}

struct CancelAllInner(Mutex<Vec<Arc<AtomicBool>>>);

impl Drop for CancelAllInner {
    fn drop(&mut self) {
        if let Ok(flags) = self.0.lock() {
            for flag in flags.iter() {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }
}

#[derive(Clone)]
struct CancelRegistry(Arc<CancelAllInner>);

impl PartialEq for CancelRegistry {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl CancelRegistry {
    fn new() -> Self {
        Self(Arc::new(CancelAllInner(Mutex::new(Vec::new()))))
    }

    fn register(&self, flag: Arc<AtomicBool>) {
        if let Ok(mut flags) = self.0.0.lock() {
            flags.retain(|f| !f.load(Ordering::Relaxed));
            flags.push(flag);
        }
    }

    fn cancel_all(&self) {
        if let Ok(flags) = self.0.0.lock() {
            for flag in flags.iter() {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }
}

#[component]
pub fn AuthModal() -> Element {
    let ctx = use_context::<AppContext>();
    let mut auth = use_context::<AuthState>();
    let nav = use_context::<NavState>();

    let on_success = {
        let ctx = ctx.clone();
        move |new_session: Option<AuthSession>| {
            auth.show_auth_modal.set(false);
            auth.auth_modal_mode.set(AuthModalMode::AddAccount);
            if let Some(sess) = new_session {
                let ctx = ctx.clone();
                spawn(async move {
                    crate::account_ops::activate_new_account(&ctx, auth, nav, sess).await;
                });
                return;
            }
            ctx.yt.clear_stream_cache();
            auth.refresh_from_client(&ctx.yt, &ctx.store);
            let yt = ctx.yt.clone();
            let mut nav_sync = nav;
            let expected_gen = yt.auth_generation();
            spawn(async move {
                if yt.has_web_auth()
                    && let Ok(cnt) = yt.unseen_notification_count().await
                    && yt.auth_generation() == expected_gen
                {
                    auth.unseen_notifs.set(cnt);
                }
                if yt.is_signed_in()
                    && crate::playlist_sync::refresh_cloud_playlists(&yt, auth)
                        .await
                        .is_ok()
                    && yt.auth_generation() == expected_gen
                {
                    nav_sync.bump_playlists();
                }
            });
        }
    };

    let mut mounted = use_signal(|| *(auth.show_auth_modal.peek()));
    let mut close_seq = use_signal(|| 0u64);

    use_effect(move || {
        let open = (auth.show_auth_modal)();
        let next_seq = *close_seq.peek() + 1;
        close_seq.set(next_seq);
        if open {
            mounted.set(true);
        } else if *mounted.peek() {
            spawn(async move {
                tokio::time::sleep(Duration::from_millis(165)).await;
                if *close_seq.peek() == next_seq && !*auth.show_auth_modal.peek() {
                    mounted.set(false);
                }
            });
        }
    });

    let open = (auth.show_auth_modal)();
    if !mounted() && !open {
        return rsx! {};
    }

    rsx! { AuthModalDialog { on_success, closing: !open } }
}

#[component]
fn AuthModalDialog(on_success: EventHandler<Option<AuthSession>>, closing: bool) -> Element {
    let mut auth = use_context::<AuthState>();
    let nav = use_context::<NavState>();
    let ui_lang = nav.settings.read().ui_language.clone();
    let signed_in = (auth.signed_in)();
    let add_mode = matches!((auth.auth_modal_mode)(), AuthModalMode::AddAccount) || !signed_in;
    let has_web = (auth.has_web)();
    let has_tv = (auth.has_tv)();
    let mut tab = use_signal(|| default_tab(add_mode, has_web, has_tv));
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut modal_epoch = use_signal(|| 0u64);

    let cancel_registry = use_hook(CancelRegistry::new);
    #[cfg(feature = "desktop")]
    {
        let ctx = use_context::<AppContext>();
        use_hook(|| {
            let data_dir = ctx.store.data_dir().to_path_buf();
            ctx.rt
                .spawn_blocking(move || cleanup_stale_browser_profiles(&data_dir));
        });
    }

    let close_modal = {
        let registry = cancel_registry.clone();
        move || {
            registry.cancel_all();
            let next_ep = *modal_epoch.peek() + 1;
            modal_epoch.set(next_ep);
            busy.set(false);
            auth.auth_modal_mode.set(AuthModalMode::AddAccount);
            auth.show_auth_modal.set(false);
        }
    };

    let mut close_backdrop = close_modal.clone();
    let mut close_btn = close_modal;

    #[cfg(any(feature = "desktop", target_os = "android"))]
    let browser_tab_btn = rsx! {
        button {
            class: if tab() == AuthTab::Browser { "chip active" } else { "chip" },
            r#type: "button",
            style: "display: inline-flex; align-items: center; gap: 5px;",
            disabled: busy(),
            onclick: move |_| {
                error.set(None);
                tab.set(AuthTab::Browser);
            },
            {crate::i18n::tr(&ui_lang, "Browser")}
            if !add_mode && has_web {
                IconCheck { size: 13 }
            }
        }
    };
    #[cfg(not(any(feature = "desktop", target_os = "android")))]
    let browser_tab_btn = rsx! {};

    let tab_body = match tab() {
        #[cfg(any(feature = "desktop", target_os = "android"))]
        AuthTab::Browser => rsx! {
            BrowserAuthTab {
                busy,
                error,
                modal_epoch,
                add_mode,
                cancel_registry: cancel_registry.clone(),
                on_success,
            }
        },
        AuthTab::TvCode => rsx! {
            TvCodeAuthTab {
                busy,
                error,
                modal_epoch,
                add_mode,
                cancel_registry: cancel_registry.clone(),
                on_success,
            }
        },
        AuthTab::Cookies => rsx! {
            CookiesAuthTab {
                busy,
                error,
                modal_epoch,
                add_mode,
                cancel_registry: cancel_registry.clone(),
                on_success,
            }
        },
    };

    let tab_key = match tab() {
        #[cfg(any(feature = "desktop", target_os = "android"))]
        AuthTab::Browser => "browser",
        AuthTab::TvCode => "tv",
        AuthTab::Cookies => "cookies",
    };

    let heading = if add_mode && signed_in {
        crate::i18n::tr(&ui_lang, "Add account")
    } else {
        crate::i18n::tr(&ui_lang, "Sign in to YouTube")
    };

    rsx! {
        div {
            class: if closing { "modal-backdrop is-closing" } else { "modal-backdrop" },
            onclick: move |_| {
                if !closing && !*busy.peek() {
                    close_backdrop();
                }
            },
            div {
                class: "modal-dialog",
                onclick: move |e: MouseEvent| e.stop_propagation(),
                div { class: "modal-header",
                    h2 { style: "font-size: 18px; font-weight: 700;", "{heading}" }
                    button {
                        class: "icon-btn",
                        r#type: "button",
                        title: crate::i18n::tr(&ui_lang, "Close"),
                        aria_label: crate::i18n::tr(&ui_lang, "Close"),
                        onclick: move |_| close_btn(),
                        IconClose { size: 18 }
                    }
                }

                div { class: "modal-tabs",
                    {browser_tab_btn}
                    button {
                        class: if tab() == AuthTab::TvCode { "chip active" } else { "chip" },
                        r#type: "button",
                        style: "display: inline-flex; align-items: center; gap: 5px;",
                        disabled: busy(),
                        onclick: move |_| {
                            error.set(None);
                            tab.set(AuthTab::TvCode);
                        },
                        {crate::i18n::tr(&ui_lang, "TV Code")}
                        if !add_mode && has_tv {
                            IconCheck { size: 13 }
                        }
                    }
                    button {
                        class: if tab() == AuthTab::Cookies { "chip active" } else { "chip" },
                        r#type: "button",
                        style: "display: inline-flex; align-items: center; gap: 5px;",
                        disabled: busy(),
                        onclick: move |_| {
                            error.set(None);
                            tab.set(AuthTab::Cookies);
                        },
                        {crate::i18n::tr(&ui_lang, "Cookies")}
                        if !add_mode && has_web {
                            IconCheck { size: 13 }
                        }
                    }
                }

                if let Some(err) = error() {
                    div {
                        class: "status-box status-err",
                        style: "padding: 10px 12px; margin: 0 0 12px;",
                        "{err}"
                    }
                }

                for (tk, body) in std::iter::once((tab_key, tab_body)) {
                    div {
                        key: "{tk}",
                        class: "tab-panel-enter",
                        {body}
                    }
                }
            }
        }
    }
}

#[cfg(any(feature = "desktop", target_os = "android"))]
#[component]
fn BrowserAuthTab(
    mut busy: Signal<bool>,
    mut error: Signal<Option<String>>,
    modal_epoch: Signal<u64>,
    add_mode: bool,
    cancel_registry: CancelRegistry,
    on_success: EventHandler<Option<AuthSession>>,
) -> Element {
    let ctx = use_context::<AppContext>();
    let nav = use_context::<NavState>();
    let ui_lang = nav.settings.read().ui_language.clone();
    let mut local_cancel = use_signal(|| None::<Arc<AtomicBool>>);

    #[cfg(feature = "desktop")]
    {
        let detected = use_hook(yt_core::detected_browser_name);
        let button_label = match &detected {
            Some(name) => format!("{} {name}", crate::i18n::tr(&ui_lang, "Sign in with")),
            None => crate::i18n::tr(&ui_lang, "Sign in with Chrome / Edge").to_string(),
        };

        return rsx! {
            div { style: "display: flex; flex-direction: column; gap: 12px;",
                if detected.is_none() {
                    div { class: "card-sub",
                        {crate::i18n::tr(&ui_lang, "No supported browser detected on this device. Try TV Code or Cookies instead.")}
                    }
                } else {
                    div { class: "card-sub",
                        {crate::i18n::tr(&ui_lang, "A browser window will open so you can sign in to your Google account.")}
                    }
                }

                if busy() {
                    div { class: "device-code-box", style: "margin: 0;",
                        div { style: "font-weight: 600;", {crate::i18n::tr(&ui_lang, "Waiting for browser sign-in...")} }
                        div { class: "card-sub", style: "margin-top: 4px;",
                            {crate::i18n::tr(&ui_lang, "Finish signing in inside the opened browser window.")}
                        }
                    }
                    div { class: "row-gap",
                        button {
                            class: "btn",
                            r#type: "button",
                            onclick: move |_| {
                                if let Some(flag) = local_cancel.peek().as_ref() {
                                    flag.store(true, Ordering::SeqCst);
                                }
                                busy.set(false);
                                local_cancel.set(None);
                            },
                            {crate::i18n::tr(&ui_lang, "Cancel")}
                        }
                    }
                } else {
                    div { class: "row-gap",
                        button {
                            class: "btn btn-primary",
                            r#type: "button",
                            disabled: detected.is_none(),
                            onclick: {
                                let yt = ctx.yt.clone();
                                let store = ctx.store.clone();
                                let registry = cancel_registry.clone();
                                move |_| {
                                    let flag = Arc::new(AtomicBool::new(false));
                                    registry.register(Arc::clone(&flag));
                                    local_cancel.set(Some(Arc::clone(&flag)));
                                    busy.set(true);
                                    error.set(None);
                                    let epoch = *modal_epoch.peek();
                                    let target_yt = if add_mode {
                                        yt.detached_client()
                                    } else {
                                        yt.clone()
                                    };
                                    let profile_dir = ephemeral_browser_profile_dir(store.data_dir());
                                    spawn(async move {
                                        let res = target_yt.browser_sign_in(profile_dir.clone(), Arc::clone(&flag)).await;
                                        let _ = std::fs::remove_dir_all(&profile_dir);
                                        if *modal_epoch.peek() != epoch || flag.load(Ordering::SeqCst) {
                                            return;
                                        }
                                        busy.set(false);
                                        local_cancel.set(None);
                                        match res {
                                            Ok(_) => {
                                                let next = if add_mode {
                                                    Some(target_yt.auth_session())
                                                } else {
                                                    None
                                                };
                                                on_success.call(next);
                                            }
                                            Err(e) => error.set(Some(e.to_string())),
                                        }
                                    });
                                }
                            },
                            "{button_label}"
                        }
                    }
                }
            }
        };
    }

    #[cfg(target_os = "android")]
    {
        rsx! {
            div { style: "display: flex; flex-direction: column; gap: 12px;",
                div { class: "card-sub",
                    {crate::i18n::tr(&ui_lang, "A browser window will open so you can sign in to your Google account.")}
                }

                if busy() {
                    div { class: "device-code-box", style: "margin: 0;",
                        div { style: "font-weight: 600;", {crate::i18n::tr(&ui_lang, "Waiting for browser sign-in...")} }
                        div { class: "card-sub", style: "margin-top: 4px;",
                            {crate::i18n::tr(&ui_lang, "Finish signing in inside the opened browser window.")}
                        }
                    }
                    div { class: "row-gap",
                        button {
                            class: "btn",
                            r#type: "button",
                            onclick: move |_| {
                                if let Some(flag) = local_cancel.peek().as_ref() {
                                    flag.store(true, Ordering::SeqCst);
                                }
                                crate::android::cancel_google_login();
                                busy.set(false);
                                local_cancel.set(None);
                            },
                            {crate::i18n::tr(&ui_lang, "Cancel")}
                        }
                    }
                } else {
                    div { class: "row-gap",
                        button {
                            class: "btn btn-primary",
                            r#type: "button",
                            onclick: {
                                let yt = ctx.yt.clone();
                                let registry = cancel_registry.clone();
                                move |_| {
                                    let flag = Arc::new(AtomicBool::new(false));
                                    registry.register(Arc::clone(&flag));
                                    local_cancel.set(Some(Arc::clone(&flag)));
                                    busy.set(true);
                                    error.set(None);
                                    let epoch = *modal_epoch.peek();
                                    let yt = yt.clone();
                                    let rx = crate::android::open_google_login();
                                    spawn(async move {
                                        let cookie_res = tokio::select! {
                                            res = rx => match res {
                                                Ok(inner) => inner,
                                                Err(_) => Err("cancelled".to_string()),
                                            },
                                            _ = async {
                                                while !flag.load(Ordering::SeqCst) {
                                                    tokio::time::sleep(Duration::from_millis(100)).await;
                                                }
                                            } => {
                                                crate::android::cancel_google_login();
                                                Err("cancelled".to_string())
                                            }
                                        };
                                        if *modal_epoch.peek() != epoch || flag.load(Ordering::SeqCst) {
                                            return;
                                        }
                                        match cookie_res {
                                            Ok(cookie_header) => {
                                                let target_yt = if add_mode {
                                                    yt.detached_client()
                                                } else {
                                                    yt.clone()
                                                };
                                                let res = target_yt
                                                    .connect_web_cookie_header_with_cancel(&cookie_header, Some(&flag))
                                                    .await;
                                                if *modal_epoch.peek() != epoch || flag.load(Ordering::SeqCst) {
                                                    return;
                                                }
                                                busy.set(false);
                                                local_cancel.set(None);
                                                match res {
                                                    Ok(_) => {
                                                        let next = if add_mode {
                                                            Some(target_yt.auth_session())
                                                        } else {
                                                            None
                                                        };
                                                        on_success.call(next);
                                                    }
                                                    Err(e) => error.set(Some(e.to_string())),
                                                }
                                            }
                                            Err(reason) => {
                                                busy.set(false);
                                                local_cancel.set(None);
                                                if reason != "cancelled" {
                                                    error.set(Some(reason));
                                                }
                                            }
                                        }
                                    });
                                }
                            },
                            {crate::i18n::tr(&ui_lang, "Sign in with Google")}
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn TvCodeAuthTab(
    mut busy: Signal<bool>,
    mut error: Signal<Option<String>>,
    modal_epoch: Signal<u64>,
    add_mode: bool,
    cancel_registry: CancelRegistry,
    on_success: EventHandler<Option<AuthSession>>,
) -> Element {
    let ctx = use_context::<AppContext>();
    let auth = use_context::<AuthState>();
    let nav = use_context::<NavState>();
    let ui_lang = nav.settings.read().ui_language.clone();

    let mut loading = use_signal(|| false);
    let mut device_code = use_signal(|| None::<DeviceCode>);
    let mut status_text = use_signal(|| None::<String>);
    let mut copied = use_signal(|| false);
    let mut copy_seq = use_signal(|| 0u64);
    let mut tv_epoch = use_signal(|| 0u64);
    let mut active_flag = use_signal(|| None::<Arc<AtomicBool>>);

    let tab_cancel = use_hook(CancelRegistry::new);
    {
        let drop_cancel = tab_cancel.clone();
        use_drop(move || {
            drop_cancel.cancel_all();
        });
    }

    let start_auth = {
        let yt = ctx.yt.clone();
        let registry = cancel_registry.clone();
        let tab_registry = tab_cancel.clone();
        let lang_wait = ui_lang.clone();
        move |_| {
            if let Some(prev) = active_flag.peek().as_ref() {
                prev.store(true, Ordering::SeqCst);
            }
            let next_tv_ep = *tv_epoch.peek() + 1;
            tv_epoch.set(next_tv_ep);
            let cur_modal_ep = *modal_epoch.peek();
            let flag = Arc::new(AtomicBool::new(false));
            registry.register(Arc::clone(&flag));
            tab_registry.register(Arc::clone(&flag));
            active_flag.set(Some(Arc::clone(&flag)));

            busy.set(true);
            loading.set(true);
            error.set(None);
            device_code.set(None);
            status_text.set(None);
            copied.set(false);

            let target_yt = if add_mode {
                yt.detached_client()
            } else {
                yt.clone()
            };
            let lang_async = lang_wait.clone();
            spawn(async move {
                match target_yt.start_tv_device_auth().await {
                    Ok(dc) => {
                        if *tv_epoch.peek() != next_tv_ep
                            || *modal_epoch.peek() != cur_modal_ep
                            || flag.load(Ordering::SeqCst)
                            || !*auth.show_auth_modal.peek()
                        {
                            return;
                        }
                        let mut wait_secs = dc.interval.max(3);
                        let expires_in = dc.expires_in.max(60);
                        device_code.set(Some(dc.clone()));
                        loading.set(false);
                        status_text.set(Some(crate::i18n::tr(&lang_async, "Waiting for approval...").into()));

                        let started = Instant::now();
                        let max_wait = Duration::from_secs(expires_in);
                        loop {
                            tokio::time::sleep(Duration::from_secs(wait_secs)).await;
                            if *tv_epoch.peek() != next_tv_ep
                                || *modal_epoch.peek() != cur_modal_ep
                                || flag.load(Ordering::SeqCst)
                                || !*auth.show_auth_modal.peek()
                            {
                                break;
                            }
                            if started.elapsed() >= max_wait {
                                error.set(Some(crate::i18n::tr(&lang_async, "The code expired. Try again.").into()));
                                status_text.set(None);
                                device_code.set(None);
                                busy.set(false);
                                break;
                            }
                            match target_yt.poll_tv_device_auth_with_cancel(&dc, Some(&flag)).await {
                                Ok(DevicePollResult::Pending) => {}
                                Ok(DevicePollResult::SlowDown) => {
                                    wait_secs = wait_secs.saturating_add(2);
                                }
                                Ok(DevicePollResult::Done(_)) => {
                                    if *tv_epoch.peek() == next_tv_ep
                                        && *modal_epoch.peek() == cur_modal_ep
                                        && !flag.load(Ordering::SeqCst)
                                    {
                                        busy.set(false);
                                        let next = if add_mode {
                                            Some(target_yt.auth_session())
                                        } else {
                                            None
                                        };
                                        on_success.call(next);
                                    }
                                    break;
                                }
                                Err(e) => {
                                    if *tv_epoch.peek() == next_tv_ep
                                        && *modal_epoch.peek() == cur_modal_ep
                                        && !flag.load(Ordering::SeqCst)
                                    {
                                        busy.set(false);
                                        device_code.set(None);
                                        error.set(Some(e.to_string()));
                                        status_text.set(None);
                                    }
                                    break;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if *tv_epoch.peek() == next_tv_ep
                            && *modal_epoch.peek() == cur_modal_ep
                            && !flag.load(Ordering::SeqCst)
                        {
                            loading.set(false);
                            busy.set(false);
                            error.set(Some(e.to_string()));
                        }
                    }
                }
            });
        }
    };

    rsx! {
        div { style: "display: flex; flex-direction: column; gap: 10px;",
            div { class: "card-sub",
                {crate::i18n::tr(&ui_lang, "Link your account using a one-time code on any device.")}
            }
            div { class: "card-sub",
                {crate::i18n::tr(&ui_lang, "Supports feeds, likes, subscriptions, and watch history. Browser or Cookies sign-in is required for comments, playlists, notifications, and channel switching.")}
            }

            if let Some(dc) = device_code() {
                {
                    let ver_url = if dc.verification_url.trim().is_empty() {
                        "https://www.google.com/device".to_string()
                    } else {
                        dc.verification_url.clone()
                    };
                    let ver_url_click = ver_url.clone();
                    let code_str = dc.user_code.clone();
                    let code_copy = code_str.clone();
                    rsx! {
                        div { class: "device-code-box",
                            div { class: "card-sub", {crate::i18n::tr(&ui_lang, "Visit this link and enter the code:")} }
                            div { style: "margin: 6px 0;",
                                a {
                                    href: "{ver_url}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    style: "color: var(--info); font-weight: 600; text-decoration: underline;",
                                    onclick: move |e: MouseEvent| {
                                        e.prevent_default();
                                        crate::ui::shell::open_external_url(&ver_url_click);
                                    },
                                    "{ver_url}"
                                }
                            }
                            div { class: "device-code-value", "{code_str}" }
                            div { class: "row-gap", style: "justify-content: center; margin-top: 8px;",
                                button {
                                    class: "btn btn-primary",
                                    r#type: "button",
                                    onclick: move |_| {
                                        let json_code = serde_json::to_string(&code_copy)
                                            .unwrap_or_else(|_| "\"\"".into());
                                        let _ = document::eval(&format!(
                                            r#"(function(t) {{
                                                if (navigator.clipboard && navigator.clipboard.writeText) {{
                                                    navigator.clipboard.writeText(t).catch(() => fallbackCopy(t));
                                                }} else {{
                                                    fallbackCopy(t);
                                                }}
                                                function fallbackCopy(val) {{
                                                    const ta = document.createElement('textarea');
                                                    ta.value = val;
                                                    ta.setAttribute('readonly', '');
                                                    ta.style.position = 'fixed';
                                                    ta.style.left = '-9999px';
                                                    document.body.appendChild(ta);
                                                    ta.select();
                                                    try {{ document.execCommand('copy'); }} catch (_) {{}}
                                                    document.body.removeChild(ta);
                                                }}
                                            }})({json_code});"#
                                        ));
                                        let next_copy = *copy_seq.peek() + 1;
                                        copy_seq.set(next_copy);
                                        copied.set(true);
                                        spawn(async move {
                                            tokio::time::sleep(Duration::from_millis(1500)).await;
                                            if *copy_seq.peek() == next_copy {
                                                copied.set(false);
                                            }
                                        });
                                    },
                                    {if copied() { crate::i18n::tr(&ui_lang, "Copied") } else { crate::i18n::tr(&ui_lang, "Copy code") }}
                                }
                                button {
                                    class: "btn",
                                    r#type: "button",
                                    onclick: move |_| {
                                        if let Some(flag) = active_flag.peek().as_ref() {
                                            flag.store(true, Ordering::SeqCst);
                                        }
                                        let next_tv_ep = *tv_epoch.peek() + 1;
                                        tv_epoch.set(next_tv_ep);
                                        device_code.set(None);
                                        status_text.set(None);
                                        busy.set(false);
                                    },
                                    {crate::i18n::tr(&ui_lang, "Cancel")}
                                }
                            }
                            if let Some(st) = status_text() {
                                div { class: "card-sub", style: "margin-top: 10px;", "{st}" }
                            }
                        }
                    }
                }
            } else {
                div { class: "row-gap",
                    button {
                        class: "btn btn-primary",
                        r#type: "button",
                        disabled: loading(),
                        onclick: start_auth,
                        {if loading() { crate::i18n::tr(&ui_lang, "Requesting code...") } else { crate::i18n::tr(&ui_lang, "Get Sign-In Code") }}
                    }
                }
            }
        }
    }
}

#[component]
fn CookiesAuthTab(
    mut busy: Signal<bool>,
    mut error: Signal<Option<String>>,
    modal_epoch: Signal<u64>,
    add_mode: bool,
    cancel_registry: CancelRegistry,
    on_success: EventHandler<Option<AuthSession>>,
) -> Element {
    let ctx = use_context::<AppContext>();
    let nav = use_context::<NavState>();
    let ui_lang = nav.settings.read().ui_language.clone();
    let mut cookie_text = use_signal(String::new);

    rsx! {
        div { style: "display: flex; flex-direction: column; gap: 12px;",
            div { style: "display: flex; flex-direction: column; gap: 6px;",
                label {
                    r#for: "yt-cookie-file",
                    style: "font-weight: 600; font-size: 13px;",
                    {crate::i18n::tr(&ui_lang, "Upload cookies file (.txt)")}
                }
                div { class: "row-gap",
                    button {
                        class: "btn",
                        r#type: "button",
                        disabled: busy(),
                        onclick: move |_| {
                            let _ = document::eval("document.getElementById('yt-cookie-file')?.click();");
                        },
                        IconFolder { size: 16 }
                        span { {crate::i18n::tr(&ui_lang, "Choose cookies.txt")} }
                    }
                    input {
                        id: "yt-cookie-file",
                        style: "display: none;",
                        r#type: "file",
                        accept: ".txt",
                        disabled: busy(),
                    onchange: {
                        let yt = ctx.yt.clone();
                        let registry = cancel_registry.clone();
                        move |_| {
                            if *busy.peek() {
                                return;
                            }
                            let flag = Arc::new(AtomicBool::new(false));
                            registry.register(Arc::clone(&flag));
                            busy.set(true);
                            error.set(None);
                            let yt = yt.clone();
                            let epoch = *modal_epoch.peek();
                            spawn(async move {
                                let script = r#"
                                    (async () => {
                                        const inp = document.getElementById('yt-cookie-file');
                                        const file = inp && inp.files && inp.files[0];
                                        if (!file) { dioxus.send(null); return; }
                                        try {
                                            const t = await file.text();
                                            inp.value = '';
                                            dioxus.send(t);
                                        } catch (_) {
                                            dioxus.send(null);
                                        }
                                    })();
                                "#;
                                let mut eval = document::eval(script);
                                let text_opt = eval
                                    .recv::<serde_json::Value>()
                                    .await
                                    .ok()
                                    .and_then(|v| v.as_str().map(str::to_string));
                                if *modal_epoch.peek() != epoch || flag.load(Ordering::SeqCst) {
                                    return;
                                }
                                if let Some(text) = text_opt {
                                    let target_yt = if add_mode {
                                        yt.detached_client()
                                    } else {
                                        yt.clone()
                                    };
                                    match target_yt.connect_web_cookies_txt_with_cancel(&text, Some(&flag)).await {
                                        Ok(_) => {
                                            if *modal_epoch.peek() == epoch && !flag.load(Ordering::SeqCst) {
                                                busy.set(false);
                                                let next = if add_mode {
                                                    Some(target_yt.auth_session())
                                                } else {
                                                    None
                                                };
                                                on_success.call(next);
                                            }
                                        }
                                        Err(e) => {
                                            if *modal_epoch.peek() == epoch && !flag.load(Ordering::SeqCst) {
                                                busy.set(false);
                                                error.set(Some(e.to_string()));
                                            }
                                        }
                                    }
                                } else {
                                    busy.set(false);
                                }
                            });
                        }
                    },
                    }
                }
            }

            div { style: "display: flex; flex-direction: column; gap: 6px;",
                label {
                    style: "font-weight: 600; font-size: 13px;",
                    {crate::i18n::tr(&ui_lang, "Or paste cookies")}
                }
                textarea {
                    class: "cookie-textarea",
                    placeholder: crate::i18n::tr(&ui_lang, "Paste exported cookies.txt contents or Cookie header"),
                    disabled: busy(),
                    value: "{cookie_text()}",
                    oninput: move |e| cookie_text.set(e.value()),
                }
            }

            div { class: "row-gap",
                button {
                    class: "btn btn-primary",
                    r#type: "button",
                    disabled: busy() || cookie_text().trim().is_empty(),
                    onclick: {
                        let yt = ctx.yt.clone();
                        let registry = cancel_registry.clone();
                        move |_| {
                            if *busy.peek() {
                                return;
                            }
                            let raw = cookie_text().trim().to_string();
                            if raw.is_empty() {
                                return;
                            }
                            let flag = Arc::new(AtomicBool::new(false));
                            registry.register(Arc::clone(&flag));
                            busy.set(true);
                            error.set(None);
                            let target_yt = if add_mode {
                                yt.detached_client()
                            } else {
                                yt.clone()
                            };
                            let epoch = *modal_epoch.peek();
                            spawn(async move {
                                let res = target_yt.connect_web_cookie_header_with_cancel(&raw, Some(&flag)).await;
                                if *modal_epoch.peek() != epoch || flag.load(Ordering::SeqCst) {
                                    return;
                                }
                                busy.set(false);
                                match res {
                                    Ok(_) => {
                                        let next = if add_mode {
                                            Some(target_yt.auth_session())
                                        } else {
                                            None
                                        };
                                        on_success.call(next);
                                    }
                                    Err(e) => error.set(Some(e.to_string())),
                                }
                            });
                        }
                    },
                    {if busy() { crate::i18n::tr(&ui_lang, "Connecting...") } else { crate::i18n::tr(&ui_lang, "Connect Cookies") }}
                }
            }
        }
    }
}
