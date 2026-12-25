use jni::JNIEnv;
use jni::JavaVM;
use jni::objects::{JObject, JString, JValue};
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean};
use std::ffi::{CString, c_char, c_int};
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use tokio::sync::{mpsc, oneshot};

const ANDROID_LOG_ERROR: c_int = 6;

#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

static PANIC_HOOK_ONCE: Once = Once::new();
static CAN_HANDLE_BACK: AtomicBool = AtomicBool::new(false);
static APP_BACKGROUNDED: AtomicBool = AtomicBool::new(false);
static BACK_TX: Mutex<Option<mpsc::UnboundedSender<()>>> = Mutex::new(None);
static GOOGLE_LOGIN_TX: Mutex<Option<oneshot::Sender<Result<String, String>>>> = Mutex::new(None);
static MEDIA_PICK_TX: Mutex<Option<oneshot::Sender<Result<PickedMediaFile, String>>>> =
    Mutex::new(None);
static PIP_TX: OnceLock<Mutex<Option<mpsc::UnboundedSender<bool>>>> = OnceLock::new();
static MEDIA_ACTION_TX: OnceLock<Mutex<Option<mpsc::UnboundedSender<String>>>> = OnceLock::new();
static NETWORK_CHANGE_TX: OnceLock<Mutex<Option<mpsc::UnboundedSender<String>>>> = OnceLock::new();
static BACKGROUND_TX: OnceLock<Mutex<Option<mpsc::UnboundedSender<bool>>>> = OnceLock::new();

#[derive(Clone, Debug, serde::Deserialize)]
pub struct PickedMediaFile {
    pub path: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
}

pub fn install_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let msg = info.to_string().replace('\0', " ");
            if let (Ok(tag), Ok(text)) = (CString::new("YouTubeRust"), CString::new(msg)) {
                unsafe {
                    __android_log_write(ANDROID_LOG_ERROR, tag.as_ptr(), text.as_ptr());
                }
            }
            prev(info);
        }));
    });
}

fn with_activity<F, R>(f: F) -> Option<R>
where
    F: FnOnce(&mut JNIEnv<'_>, &JObject<'_>) -> jni::errors::Result<R>,
{
    let ctx = ndk_context::android_context();
    let vm_ptr = ctx.vm();
    let act_ptr = ctx.context();
    if vm_ptr.is_null() || act_ptr.is_null() {
        return None;
    }
    let vm = unsafe { JavaVM::from_raw(vm_ptr.cast()) }.ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(act_ptr.cast()) });
    match env.with_local_frame(16, |env| f(env, &activity)) {
        Ok(res) => Some(res),
        Err(err) => {
            let _ = env.exception_clear();
            tracing::warn!(error = %err, "Android JNI call failed");
            None
        }
    }
}

pub fn files_dir() -> Option<PathBuf> {
    with_activity(|env, activity| {
        let obj = env
            .call_method(activity, "filesDirPath", "()Ljava/lang/String;", &[])?
            .l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let jstr = JString::from(obj);
        let text: String = env.get_string(&jstr)?.into();
        if text.is_empty() {
            Ok(None)
        } else {
            Ok(Some(PathBuf::from(text)))
        }
    })
    .flatten()
}

pub fn open_external_url(url: &str) {
    with_activity(|env, activity| {
        let jurl = env.new_string(url)?;
        env.call_method(
            activity,
            "openExternalUrl",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&jurl)],
        )?;
        Ok(())
    });
}

pub fn share_file(path: &Path, mime: &str) {
    let path_str = path.to_string_lossy().into_owned();
    with_activity(|env, activity| {
        let jpath = env.new_string(&path_str)?;
        let jmime = env.new_string(mime)?;
        env.call_method(
            activity,
            "shareFile",
            "(Ljava/lang/String;Ljava/lang/String;)V",
            &[JValue::Object(&jpath), JValue::Object(&jmime)],
        )?;
        Ok(())
    });
}

pub fn install_apk(path: &Path) -> Result<(), String> {
    let path_str = path.to_str().ok_or_else(|| "Invalid APK path".to_string())?;
    if path_str.is_empty() {
        return Err("Invalid APK path".to_string());
    }
    with_activity(|env, activity| {
        let jpath = env.new_string(path_str)?;
        env.call_method(
            activity,
            "installApk",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&jpath)],
        )?;
        Ok(())
    })
    .ok_or_else(|| "Failed to launch Android APK installer".to_string())
}

pub fn set_fullscreen(enabled: bool) {
    with_activity(|env, activity| {
        env.call_method(
            activity,
            "setFullscreenMode",
            "(Z)V",
            &[JValue::Bool(u8::from(enabled))],
        )?;
        Ok(())
    });
}

pub fn set_system_bars_appearance(is_light: bool) {
    with_activity(|env, activity| {
        env.call_method(
            activity,
            "setSystemBarsAppearance",
            "(Z)V",
            &[JValue::Bool(u8::from(is_light))],
        )?;
        Ok(())
    });
}

pub fn enter_pip() {
    with_activity(|env, activity| {
        env.call_method(activity, "enterPipMode", "()V", &[])?;
        Ok(())
    });
}

#[allow(clippy::too_many_arguments)]
pub fn update_playback_service(
    has_active: bool,
    playing: bool,
    keep_alive: bool,
    audio_only: bool,
    title: &str,
    author: &str,
    thumb_url: &str,
    duration_ms: i64,
    position_ms: i64,
    playback_speed: f32,
) {
    with_activity(|env, activity| {
        let jtitle = env.new_string(title)?;
        let jauthor = env.new_string(author)?;
        let jthumb = env.new_string(thumb_url)?;
        env.call_method(
            activity,
            "updatePlaybackService",
            "(ZZZZLjava/lang/String;Ljava/lang/String;Ljava/lang/String;JJF)V",
            &[
                JValue::Bool(u8::from(has_active)),
                JValue::Bool(u8::from(playing)),
                JValue::Bool(u8::from(keep_alive)),
                JValue::Bool(u8::from(audio_only)),
                JValue::Object(&jtitle),
                JValue::Object(&jauthor),
                JValue::Object(&jthumb),
                JValue::Long(duration_ms),
                JValue::Long(position_ms),
                JValue::Float(playback_speed),
            ],
        )?;
        Ok(())
    });
}

pub fn is_app_backgrounded() -> bool {
    APP_BACKGROUNDED.load(Ordering::SeqCst)
}

pub fn take_background_receiver() -> mpsc::UnboundedReceiver<bool> {
    let (tx, rx) = mpsc::unbounded_channel();
    if let Ok(mut guard) = BACKGROUND_TX.get_or_init(|| Mutex::new(None)).lock() {
        *guard = Some(tx);
    }
    rx
}

pub fn take_pip_receiver() -> mpsc::UnboundedReceiver<bool> {
    let (tx, rx) = mpsc::unbounded_channel();
    if let Ok(mut guard) = PIP_TX.get_or_init(|| Mutex::new(None)).lock() {
        *guard = Some(tx);
    }
    rx
}

pub fn take_media_action_receiver() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    if let Ok(mut guard) = MEDIA_ACTION_TX.get_or_init(|| Mutex::new(None)).lock() {
        *guard = Some(tx);
    }
    rx
}

pub fn default_system_proxy() -> Option<String> {
    with_activity(|env, activity| {
        let obj = env
            .call_method(activity, "defaultSystemProxy", "()Ljava/lang/String;", &[])?
            .l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let jstr = JString::from(obj);
        let text: String = env.get_string(&jstr)?.into();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(trimmed.to_string()))
        }
    })
    .flatten()
}

pub fn take_network_change_receiver() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    if let Ok(mut guard) = NETWORK_CHANGE_TX.get_or_init(|| Mutex::new(None)).lock() {
        *guard = Some(tx);
    }
    rx
}

pub fn open_google_login() -> oneshot::Receiver<Result<String, String>> {
    let (tx, rx) = oneshot::channel();
    if let Ok(mut guard) = GOOGLE_LOGIN_TX.lock()
        && let Some(prev) = guard.replace(tx)
    {
        let _ = prev.send(Err("cancelled".into()));
    }
    let launched = with_activity(|env, activity| {
        env.call_method(activity, "openGoogleLogin", "()V", &[])?;
        Ok(())
    });
    if launched.is_none()
        && let Ok(mut guard) = GOOGLE_LOGIN_TX.lock()
        && let Some(pending) = guard.take()
    {
        let _ = pending.send(Err("Failed to launch Google sign-in".into()));
    }
    rx
}

pub fn cancel_google_login() {
    if let Ok(mut guard) = GOOGLE_LOGIN_TX.lock()
        && let Some(tx) = guard.take()
    {
        let _ = tx.send(Err("cancelled".into()));
    }
}

pub fn pick_media_file(mime_type: &str) -> oneshot::Receiver<Result<PickedMediaFile, String>> {
    let (tx, rx) = oneshot::channel();
    if let Ok(mut guard) = MEDIA_PICK_TX.lock()
        && let Some(prev) = guard.replace(tx)
    {
        let _ = prev.send(Err("cancelled".into()));
    }
    let launched = with_activity(|env, activity| {
        let jmime = env.new_string(mime_type)?;
        env.call_method(
            activity,
            "pickMediaFile",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&jmime)],
        )?;
        Ok(())
    });
    if launched.is_none()
        && let Ok(mut guard) = MEDIA_PICK_TX.lock()
        && let Some(pending) = guard.take()
    {
        let _ = pending.send(Err("Failed to open file picker".into()));
    }
    rx
}

pub fn set_can_handle_back(can: bool) {
    CAN_HANDLE_BACK.store(can, Ordering::SeqCst);
}

pub fn take_back_receiver() -> mpsc::UnboundedReceiver<()> {
    let (tx, rx) = mpsc::unbounded_channel();
    if let Ok(mut guard) = BACK_TX.lock() {
        *guard = Some(tx);
    }
    rx
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_onNativeBack(
    _env: JNIEnv<'_>,
    _obj: JObject<'_>,
) -> jboolean {
    if !CAN_HANDLE_BACK.load(Ordering::SeqCst) {
        return JNI_FALSE;
    }
    if let Ok(guard) = BACK_TX.lock()
        && let Some(tx) = guard.as_ref()
        && tx.send(()).is_ok()
    {
        return JNI_TRUE;
    }
    JNI_FALSE
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_onGoogleLoginCookies(
    mut env: JNIEnv<'_>,
    _obj: JObject<'_>,
    cookies: JString<'_>,
) {
    let cookie_str = env
        .get_string(&cookies)
        .map(String::from)
        .unwrap_or_default();
    if let Ok(mut guard) = GOOGLE_LOGIN_TX.lock()
        && let Some(tx) = guard.take()
    {
        if cookie_str.trim().is_empty() {
            let _ = tx.send(Err("Empty cookies".into()));
        } else {
            let _ = tx.send(Ok(cookie_str));
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_onGoogleLoginCancelled(
    mut env: JNIEnv<'_>,
    _obj: JObject<'_>,
    reason: JString<'_>,
) {
    let reason_str = env
        .get_string(&reason)
        .map(String::from)
        .unwrap_or_else(|_| "cancelled".into());
    if let Ok(mut guard) = GOOGLE_LOGIN_TX.lock()
        && let Some(tx) = guard.take()
    {
        let _ = tx.send(Err(if reason_str.is_empty() {
            "cancelled".into()
        } else {
            reason_str
        }));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_onPipModeChanged(
    _env: JNIEnv<'_>,
    _obj: JObject<'_>,
    is_pip: jboolean,
) {
    let enabled = is_pip != JNI_FALSE;
    if let Some(lock) = PIP_TX.get()
        && let Ok(guard) = lock.lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.send(enabled);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_onMediaAction(
    mut env: JNIEnv<'_>,
    _obj: JObject<'_>,
    action: JString<'_>,
) {
    let action_str = env
        .get_string(&action)
        .map(String::from)
        .unwrap_or_default();
    if action_str.is_empty() {
        return;
    }
    if let Some(lock) = MEDIA_ACTION_TX.get()
        && let Ok(guard) = lock.lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.send(action_str);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_onMediaPicked(
    mut env: JNIEnv<'_>,
    _obj: JObject<'_>,
    payload_json: JString<'_>,
) {
    let parsed = match env.get_string(&payload_json) {
        Ok(jstr) => {
            let json_str = String::from(jstr);
            match serde_json::from_str::<PickedMediaFile>(&json_str) {
                Ok(file) if file.path.trim().is_empty() => Err("Picked media path is empty".into()),
                Ok(file) => Ok(file),
                Err(err) => Err(format!("Invalid picked media payload: {err}")),
            }
        }
        Err(err) => Err(format!("Failed to read picked media payload: {err}")),
    };
    if let Ok(mut guard) = MEDIA_PICK_TX.lock()
        && let Some(tx) = guard.take()
    {
        let _ = tx.send(parsed);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_onMediaPickFailed(
    mut env: JNIEnv<'_>,
    _obj: JObject<'_>,
    reason: JString<'_>,
) {
    let reason_str = env
        .get_string(&reason)
        .map(String::from)
        .unwrap_or_else(|_| "cancelled".into());
    if let Ok(mut guard) = MEDIA_PICK_TX.lock()
        && let Some(tx) = guard.take()
    {
        let _ = tx.send(Err(if reason_str.trim().is_empty() {
            "cancelled".into()
        } else {
            reason_str
        }));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_onNetworkChanged(
    mut env: JNIEnv<'_>,
    _obj: JObject<'_>,
    system_proxy: JString<'_>,
) {
    let proxy_str = env
        .get_string(&system_proxy)
        .map(String::from)
        .unwrap_or_default();
    if let Some(lock) = NETWORK_CHANGE_TX.get()
        && let Ok(guard) = lock.lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.send(proxy_str);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_onAppBackgroundChanged(
    _env: JNIEnv<'_>,
    _obj: JObject<'_>,
    backgrounded: jboolean,
) {
    let is_bg = backgrounded != JNI_FALSE;
    APP_BACKGROUNDED.store(is_bg, Ordering::SeqCst);
    if let Some(lock) = BACKGROUND_TX.get()
        && let Ok(guard) = lock.lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.send(is_bg);
    }
}
