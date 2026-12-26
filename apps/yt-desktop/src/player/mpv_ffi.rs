#![allow(dead_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_ulong, c_void};
use std::path::PathBuf;
use std::sync::Arc;

use libloading::Library;

#[repr(C)]
pub struct MpvHandle {
    _private: [u8; 0],
}

#[repr(C)]
pub struct MpvRenderContext {
    _private: [u8; 0],
}

pub type MpvFormat = c_int;
pub type MpvEventId = c_int;
pub type MpvEndFileReason = c_int;
pub type MpvRenderParamType = c_int;
pub type MpvLogLevel = c_int;

pub const MPV_ERROR_SUCCESS: c_int = 0;
pub const MPV_ERROR_EVENT_QUEUE_FULL: c_int = -1;
pub const MPV_ERROR_NOMEM: c_int = -2;
pub const MPV_ERROR_UNINITIALIZED: c_int = -3;
pub const MPV_ERROR_INVALID_PARAMETER: c_int = -4;
pub const MPV_ERROR_OPTION_NOT_FOUND: c_int = -5;
pub const MPV_ERROR_OPTION_FORMAT: c_int = -6;
pub const MPV_ERROR_OPTION_ERROR: c_int = -7;
pub const MPV_ERROR_PROPERTY_NOT_FOUND: c_int = -8;
pub const MPV_ERROR_PROPERTY_FORMAT: c_int = -9;
pub const MPV_ERROR_PROPERTY_UNAVAILABLE: c_int = -10;
pub const MPV_ERROR_PROPERTY_ERROR: c_int = -11;
pub const MPV_ERROR_COMMAND: c_int = -12;
pub const MPV_ERROR_LOADING_FAILED: c_int = -13;
pub const MPV_ERROR_AO_INIT_FAILED: c_int = -14;
pub const MPV_ERROR_VO_INIT_FAILED: c_int = -15;
pub const MPV_ERROR_NOTHING_TO_PLAY: c_int = -16;
pub const MPV_ERROR_UNKNOWN_FORMAT: c_int = -17;
pub const MPV_ERROR_UNSUPPORTED: c_int = -18;
pub const MPV_ERROR_NOT_IMPLEMENTED: c_int = -19;
pub const MPV_ERROR_GENERIC: c_int = -20;

pub const MPV_FORMAT_NONE: MpvFormat = 0;
pub const MPV_FORMAT_STRING: MpvFormat = 1;
pub const MPV_FORMAT_OSD_STRING: MpvFormat = 2;
pub const MPV_FORMAT_FLAG: MpvFormat = 3;
pub const MPV_FORMAT_INT64: MpvFormat = 4;
pub const MPV_FORMAT_DOUBLE: MpvFormat = 5;
pub const MPV_FORMAT_NODE: MpvFormat = 6;
pub const MPV_FORMAT_NODE_ARRAY: MpvFormat = 7;
pub const MPV_FORMAT_NODE_MAP: MpvFormat = 8;
pub const MPV_FORMAT_BYTE_ARRAY: MpvFormat = 9;

pub const MPV_EVENT_NONE: MpvEventId = 0;
pub const MPV_EVENT_SHUTDOWN: MpvEventId = 1;
pub const MPV_EVENT_LOG_MESSAGE: MpvEventId = 2;
pub const MPV_EVENT_GET_PROPERTY_REPLY: MpvEventId = 3;
pub const MPV_EVENT_SET_PROPERTY_REPLY: MpvEventId = 4;
pub const MPV_EVENT_COMMAND_REPLY: MpvEventId = 5;
pub const MPV_EVENT_START_FILE: MpvEventId = 6;
pub const MPV_EVENT_END_FILE: MpvEventId = 7;
pub const MPV_EVENT_FILE_LOADED: MpvEventId = 8;
pub const MPV_EVENT_VIDEO_RECONFIG: MpvEventId = 17;
pub const MPV_EVENT_AUDIO_RECONFIG: MpvEventId = 18;
pub const MPV_EVENT_SEEK: MpvEventId = 20;
pub const MPV_EVENT_PLAYBACK_RESTART: MpvEventId = 21;
pub const MPV_EVENT_PROPERTY_CHANGE: MpvEventId = 22;
pub const MPV_EVENT_QUEUE_OVERFLOW: MpvEventId = 24;
pub const MPV_EVENT_HOOK: MpvEventId = 25;

pub const MPV_LOG_LEVEL_NONE: MpvLogLevel = 0;
pub const MPV_LOG_LEVEL_FATAL: MpvLogLevel = 10;
pub const MPV_LOG_LEVEL_ERROR: MpvLogLevel = 20;
pub const MPV_LOG_LEVEL_WARN: MpvLogLevel = 30;
pub const MPV_LOG_LEVEL_INFO: MpvLogLevel = 40;
pub const MPV_LOG_LEVEL_V: MpvLogLevel = 50;
pub const MPV_LOG_LEVEL_DEBUG: MpvLogLevel = 60;
pub const MPV_LOG_LEVEL_TRACE: MpvLogLevel = 70;

pub const MPV_END_FILE_REASON_EOF: MpvEndFileReason = 0;
pub const MPV_END_FILE_REASON_STOP: MpvEndFileReason = 2;
pub const MPV_END_FILE_REASON_QUIT: MpvEndFileReason = 3;
pub const MPV_END_FILE_REASON_ERROR: MpvEndFileReason = 4;
pub const MPV_END_FILE_REASON_REDIRECT: MpvEndFileReason = 5;

pub const MPV_RENDER_PARAM_INVALID: MpvRenderParamType = 0;
pub const MPV_RENDER_PARAM_API_TYPE: MpvRenderParamType = 1;
pub const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: MpvRenderParamType = 2;
pub const MPV_RENDER_PARAM_OPENGL_FBO: MpvRenderParamType = 3;
pub const MPV_RENDER_PARAM_FLIP_Y: MpvRenderParamType = 4;
pub const MPV_RENDER_PARAM_DEPTH: MpvRenderParamType = 5;
pub const MPV_RENDER_PARAM_ICC_PROFILE: MpvRenderParamType = 6;
pub const MPV_RENDER_PARAM_AMBIENT_LIGHT: MpvRenderParamType = 7;
pub const MPV_RENDER_PARAM_X11_DISPLAY: MpvRenderParamType = 8;
pub const MPV_RENDER_PARAM_WL_DISPLAY: MpvRenderParamType = 9;
pub const MPV_RENDER_PARAM_ADVANCED_CONTROL: MpvRenderParamType = 10;
pub const MPV_RENDER_PARAM_NEXT_FRAME_INFO: MpvRenderParamType = 11;
pub const MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME: MpvRenderParamType = 12;
pub const MPV_RENDER_PARAM_SKIP_RENDERING: MpvRenderParamType = 13;
pub const MPV_RENDER_PARAM_DRM_DISPLAY: MpvRenderParamType = 14;
pub const MPV_RENDER_PARAM_DRM_DRAW_SURFACE_SIZE: MpvRenderParamType = 15;
pub const MPV_RENDER_PARAM_DRM_DISPLAY_V2: MpvRenderParamType = 16;
pub const MPV_RENDER_PARAM_SW_SIZE: MpvRenderParamType = 17;
pub const MPV_RENDER_PARAM_SW_FORMAT: MpvRenderParamType = 18;
pub const MPV_RENDER_PARAM_SW_STRIDE: MpvRenderParamType = 19;
pub const MPV_RENDER_PARAM_SW_POINTER: MpvRenderParamType = 20;
pub const MPV_RENDER_PARAM_D3D11_INIT_PARAMS: MpvRenderParamType = 21;
pub const MPV_RENDER_PARAM_D3D11_FBO: MpvRenderParamType = 22;
pub const MPV_RENDER_PARAM_RENDERER: MpvRenderParamType = 23;

pub const MPV_RENDER_UPDATE_FRAME: u64 = 1 << 0;

pub const MPV_RENDER_API_TYPE_OPENGL: &CStr = c"opengl";
pub const MPV_RENDER_API_TYPE_SW: &CStr = c"sw";
pub const MPV_RENDER_API_TYPE_D3D11: &CStr = c"d3d11";
pub const MPV_RENDER_RENDERER_GPU: &CStr = c"gpu";
pub const MPV_RENDER_RENDERER_GPU_NEXT: &CStr = c"gpu-next";

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvEvent {
    pub event_id: MpvEventId,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvEventProperty {
    pub name: *const c_char,
    pub format: MpvFormat,
    pub data: *mut c_void,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvEventLogMessage {
    pub prefix: *const c_char,
    pub level: *const c_char,
    pub text: *const c_char,
    pub log_level: MpvLogLevel,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvEventStartFile {
    pub playlist_entry_id: i64,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvEventEndFile {
    pub reason: MpvEndFileReason,
    pub error: c_int,
    pub playlist_entry_id: i64,
    pub playlist_insert_id: i64,
    pub playlist_insert_num_entries: c_int,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvRenderParam {
    pub param_type: MpvRenderParamType,
    pub data: *mut c_void,
}

pub type MpvOpenglGetProcAddressFn =
    Option<unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void>;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct MpvOpenglInitParams {
    pub get_proc_address: MpvOpenglGetProcAddressFn,
    pub get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvOpenglFbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

pub type MpvRenderUpdateFn = Option<unsafe extern "C" fn(cb_ctx: *mut c_void)>;

type FnClientApiVersion = unsafe extern "C" fn() -> c_ulong;
type FnErrorString = unsafe extern "C" fn(error: c_int) -> *const c_char;
type FnFree = unsafe extern "C" fn(data: *mut c_void);
type FnCreate = unsafe extern "C" fn() -> *mut MpvHandle;
type FnInitialize = unsafe extern "C" fn(ctx: *mut MpvHandle) -> c_int;
type FnTerminateDestroy = unsafe extern "C" fn(ctx: *mut MpvHandle);
type FnSetOptionString =
    unsafe extern "C" fn(ctx: *mut MpvHandle, name: *const c_char, data: *const c_char) -> c_int;
type FnCommand = unsafe extern "C" fn(ctx: *mut MpvHandle, args: *const *const c_char) -> c_int;
type FnCommandAsync = unsafe extern "C" fn(
    ctx: *mut MpvHandle,
    reply_userdata: u64,
    args: *const *const c_char,
) -> c_int;
type FnSetProperty = unsafe extern "C" fn(
    ctx: *mut MpvHandle,
    name: *const c_char,
    format: MpvFormat,
    data: *mut c_void,
) -> c_int;
type FnSetPropertyString =
    unsafe extern "C" fn(ctx: *mut MpvHandle, name: *const c_char, data: *const c_char) -> c_int;
type FnSetPropertyAsync = unsafe extern "C" fn(
    ctx: *mut MpvHandle,
    reply_userdata: u64,
    name: *const c_char,
    format: MpvFormat,
    data: *mut c_void,
) -> c_int;
type FnGetProperty = unsafe extern "C" fn(
    ctx: *mut MpvHandle,
    name: *const c_char,
    format: MpvFormat,
    data: *mut c_void,
) -> c_int;
type FnGetPropertyString =
    unsafe extern "C" fn(ctx: *mut MpvHandle, name: *const c_char) -> *mut c_char;
type FnObserveProperty = unsafe extern "C" fn(
    mpv: *mut MpvHandle,
    reply_userdata: u64,
    name: *const c_char,
    format: MpvFormat,
) -> c_int;
type FnWaitEvent = unsafe extern "C" fn(ctx: *mut MpvHandle, timeout: f64) -> *mut MpvEvent;
type FnWakeup = unsafe extern "C" fn(ctx: *mut MpvHandle);
type FnRequestLogMessages =
    unsafe extern "C" fn(ctx: *mut MpvHandle, min_level: *const c_char) -> c_int;
type FnRenderContextCreate = unsafe extern "C" fn(
    res: *mut *mut MpvRenderContext,
    mpv: *mut MpvHandle,
    params: *mut MpvRenderParam,
) -> c_int;
type FnRenderContextSetUpdateCallback = unsafe extern "C" fn(
    ctx: *mut MpvRenderContext,
    callback: MpvRenderUpdateFn,
    callback_ctx: *mut c_void,
);
type FnRenderContextUpdate = unsafe extern "C" fn(ctx: *mut MpvRenderContext) -> u64;
type FnRenderContextRender =
    unsafe extern "C" fn(ctx: *mut MpvRenderContext, params: *mut MpvRenderParam) -> c_int;
type FnRenderContextReportSwap = unsafe extern "C" fn(ctx: *mut MpvRenderContext);
type FnRenderContextFree = unsafe extern "C" fn(ctx: *mut MpvRenderContext);

pub struct MpvLib {
    _library: Library,
    pub mpv_client_api_version: FnClientApiVersion,
    pub mpv_error_string: FnErrorString,
    pub mpv_free: FnFree,
    pub mpv_create: FnCreate,
    pub mpv_initialize: FnInitialize,
    pub mpv_terminate_destroy: FnTerminateDestroy,
    pub mpv_set_option_string: FnSetOptionString,
    pub mpv_command: FnCommand,
    pub mpv_command_async: FnCommandAsync,
    pub mpv_set_property: FnSetProperty,
    pub mpv_set_property_string: FnSetPropertyString,
    pub mpv_set_property_async: FnSetPropertyAsync,
    pub mpv_get_property: FnGetProperty,
    pub mpv_get_property_string: FnGetPropertyString,
    pub mpv_observe_property: FnObserveProperty,
    pub mpv_wait_event: FnWaitEvent,
    pub mpv_wakeup: FnWakeup,
    pub mpv_request_log_messages: FnRequestLogMessages,
    pub mpv_render_context_create: FnRenderContextCreate,
    pub mpv_render_context_set_update_callback: FnRenderContextSetUpdateCallback,
    pub mpv_render_context_update: FnRenderContextUpdate,
    pub mpv_render_context_render: FnRenderContextRender,
    pub mpv_render_context_report_swap: FnRenderContextReportSwap,
    pub mpv_render_context_free: FnRenderContextFree,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<MpvLib>();
};

impl MpvLib {
    pub fn candidate_library_paths() -> Vec<PathBuf> {
        let mut candidates = Vec::new();
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(PathBuf::from));

        #[cfg(target_os = "windows")]
        {
            if let Some(dir) = exe_dir.as_ref() {
                candidates.push(dir.join("libmpv-2.dll"));
                candidates.push(dir.join("mpv-2.dll"));
            }
            if let Ok(appdata) = std::env::var("APPDATA")
                && !appdata.trim().is_empty()
            {
                candidates.push(
                    PathBuf::from(appdata)
                        .join("YouTubeRust")
                        .join("libmpv-2.dll"),
                );
            }
            candidates.push(PathBuf::from("libmpv-2.dll"));
            candidates.push(PathBuf::from("mpv-2.dll"));
        }

        #[cfg(target_os = "linux")]
        {
            if let Some(dir) = exe_dir.as_ref() {
                candidates.push(dir.join("libmpv.so.2"));
            }
            candidates.push(PathBuf::from("libmpv.so.2"));
            candidates.push(PathBuf::from("libmpv.so"));
        }

        #[cfg(target_os = "macos")]
        {
            if let Some(dir) = exe_dir.as_ref() {
                candidates.push(dir.join("../Frameworks/libmpv.2.dylib"));
                candidates.push(dir.join("../Frameworks/libmpv.dylib"));
            }
            candidates.push(PathBuf::from("libmpv.2.dylib"));
            candidates.push(PathBuf::from("/opt/homebrew/lib/libmpv.2.dylib"));
            candidates.push(PathBuf::from("/usr/local/lib/libmpv.2.dylib"));
            candidates.push(PathBuf::from("libmpv.dylib"));
        }

        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        {
            let _ = exe_dir;
            candidates.push(PathBuf::from("libmpv.so.2"));
            candidates.push(PathBuf::from("libmpv.so"));
        }

        candidates
    }

    pub fn load() -> Result<(Arc<Self>, PathBuf), String> {
        let candidates = Self::candidate_library_paths();
        let mut errors = Vec::new();

        for path in candidates {
            if path.components().count() > 1 && !path.exists() {
                continue;
            }
            match Self::load_from(&path) {
                Ok(lib) => {
                    let (major, minor) = lib.api_version();
                    if major < 2 && !(major == 1 && minor >= 108) {
                        errors.push(format!(
                            "{}: unsupported libmpv API version {}.{} (need >= 2.0)",
                            path.display(),
                            major,
                            minor
                        ));
                        continue;
                    }
                    return Ok((Arc::new(lib), path));
                }
                Err(err) => errors.push(format!("{}: {err}", path.display())),
            }
        }

        Err(format!(
            "Failed to load libmpv from any candidate path: {}",
            errors.join("; ")
        ))
    }

    fn load_from(path: &std::path::Path) -> Result<Self, String> {
        // SAFETY: Loading a dynamic library is inherently unsafe; all resolved symbol
        // signatures match mpv/client.h and mpv/render.h, and `_library` outlives all pointers.
        unsafe {
            let library = Library::new(path).map_err(|e| e.to_string())?;
            macro_rules! load_sym {
                ($name:literal, $ty:ty) => {{
                    *library
                        .get::<$ty>($name.to_bytes_with_nul())
                        .map_err(|e| format!("missing symbol {}: {e}", $name.to_string_lossy()))?
                }};
            }

            let mpv_client_api_version = load_sym!(c"mpv_client_api_version", FnClientApiVersion);
            let mpv_error_string = load_sym!(c"mpv_error_string", FnErrorString);
            let mpv_free = load_sym!(c"mpv_free", FnFree);
            let mpv_create = load_sym!(c"mpv_create", FnCreate);
            let mpv_initialize = load_sym!(c"mpv_initialize", FnInitialize);
            let mpv_terminate_destroy = load_sym!(c"mpv_terminate_destroy", FnTerminateDestroy);
            let mpv_set_option_string = load_sym!(c"mpv_set_option_string", FnSetOptionString);
            let mpv_command = load_sym!(c"mpv_command", FnCommand);
            let mpv_command_async = load_sym!(c"mpv_command_async", FnCommandAsync);
            let mpv_set_property = load_sym!(c"mpv_set_property", FnSetProperty);
            let mpv_set_property_string =
                load_sym!(c"mpv_set_property_string", FnSetPropertyString);
            let mpv_set_property_async = load_sym!(c"mpv_set_property_async", FnSetPropertyAsync);
            let mpv_get_property = load_sym!(c"mpv_get_property", FnGetProperty);
            let mpv_get_property_string =
                load_sym!(c"mpv_get_property_string", FnGetPropertyString);
            let mpv_observe_property = load_sym!(c"mpv_observe_property", FnObserveProperty);
            let mpv_wait_event = load_sym!(c"mpv_wait_event", FnWaitEvent);
            let mpv_wakeup = load_sym!(c"mpv_wakeup", FnWakeup);
            let mpv_request_log_messages =
                load_sym!(c"mpv_request_log_messages", FnRequestLogMessages);
            let mpv_render_context_create =
                load_sym!(c"mpv_render_context_create", FnRenderContextCreate);
            let mpv_render_context_set_update_callback = load_sym!(
                c"mpv_render_context_set_update_callback",
                FnRenderContextSetUpdateCallback
            );
            let mpv_render_context_update =
                load_sym!(c"mpv_render_context_update", FnRenderContextUpdate);
            let mpv_render_context_render =
                load_sym!(c"mpv_render_context_render", FnRenderContextRender);
            let mpv_render_context_report_swap =
                load_sym!(c"mpv_render_context_report_swap", FnRenderContextReportSwap);
            let mpv_render_context_free =
                load_sym!(c"mpv_render_context_free", FnRenderContextFree);

            Ok(Self {
                _library: library,
                mpv_client_api_version,
                mpv_error_string,
                mpv_free,
                mpv_create,
                mpv_initialize,
                mpv_terminate_destroy,
                mpv_set_option_string,
                mpv_command,
                mpv_command_async,
                mpv_set_property,
                mpv_set_property_string,
                mpv_set_property_async,
                mpv_get_property,
                mpv_get_property_string,
                mpv_observe_property,
                mpv_wait_event,
                mpv_wakeup,
                mpv_request_log_messages,
                mpv_render_context_create,
                mpv_render_context_set_update_callback,
                mpv_render_context_update,
                mpv_render_context_render,
                mpv_render_context_report_swap,
                mpv_render_context_free,
            })
        }
    }

    pub fn api_version(&self) -> (u32, u32) {
        #[allow(clippy::unnecessary_cast)]
        let ver = unsafe { (self.mpv_client_api_version)() } as u64;
        (((ver >> 16) & 0xffff) as u32, (ver & 0xffff) as u32)
    }

    pub fn error_string(&self, error: c_int) -> String {
        let ptr = unsafe { (self.mpv_error_string)(error) };
        if ptr.is_null() {
            return format!("mpv error {error}");
        }
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }

    pub(crate) fn set_option_string(
        &self,
        handle: *mut MpvHandle,
        name: &str,
        value: &str,
    ) -> Result<(), String> {
        let c_name = to_cstring(name)?;
        let c_val = to_cstring(value)?;
        let rc = unsafe { (self.mpv_set_option_string)(handle, c_name.as_ptr(), c_val.as_ptr()) };
        self.check_rc(rc, name)
    }

    pub(crate) fn set_property_string(
        &self,
        handle: *mut MpvHandle,
        name: &str,
        value: &str,
    ) -> Result<(), String> {
        let c_name = to_cstring(name)?;
        let c_val = to_cstring(value)?;
        let rc = unsafe { (self.mpv_set_property_string)(handle, c_name.as_ptr(), c_val.as_ptr()) };
        self.check_rc(rc, name)
    }

    pub(crate) fn set_property_flag(
        &self,
        handle: *mut MpvHandle,
        name: &str,
        value: bool,
    ) -> Result<(), String> {
        let c_name = to_cstring(name)?;
        let mut flag: c_int = i32::from(value);
        let rc = unsafe {
            (self.mpv_set_property)(
                handle,
                c_name.as_ptr(),
                MPV_FORMAT_FLAG,
                std::ptr::from_mut(&mut flag).cast::<c_void>(),
            )
        };
        self.check_rc(rc, name)
    }

    pub(crate) fn set_property_double(
        &self,
        handle: *mut MpvHandle,
        name: &str,
        value: f64,
    ) -> Result<(), String> {
        let c_name = to_cstring(name)?;
        let mut val = value;
        let rc = unsafe {
            (self.mpv_set_property)(
                handle,
                c_name.as_ptr(),
                MPV_FORMAT_DOUBLE,
                std::ptr::from_mut(&mut val).cast::<c_void>(),
            )
        };
        self.check_rc(rc, name)
    }

    pub(crate) fn command(&self, handle: *mut MpvHandle, args: &[&str]) -> Result<(), String> {
        let mut c_args = Vec::with_capacity(args.len());
        for arg in args {
            c_args.push(to_cstring(arg)?);
        }
        let mut ptrs: Vec<*const c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let rc = unsafe { (self.mpv_command)(handle, ptrs.as_ptr()) };
        self.check_rc(rc, args.first().copied().unwrap_or("command"))
    }

    pub(crate) fn observe_property(
        &self,
        handle: *mut MpvHandle,
        userdata: u64,
        name: &str,
        format: MpvFormat,
    ) -> Result<(), String> {
        let c_name = to_cstring(name)?;
        let rc = unsafe { (self.mpv_observe_property)(handle, userdata, c_name.as_ptr(), format) };
        self.check_rc(rc, name)
    }

    pub(crate) fn request_log_messages(
        &self,
        handle: *mut MpvHandle,
        min_level: &str,
    ) -> Result<(), String> {
        let c_level = to_cstring(min_level)?;
        let rc = unsafe { (self.mpv_request_log_messages)(handle, c_level.as_ptr()) };
        self.check_rc(rc, "mpv_request_log_messages")
    }

    fn check_rc(&self, rc: c_int, op: &str) -> Result<(), String> {
        if rc >= MPV_ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("{op}: {} ({rc})", self.error_string(rc)))
        }
    }
}

fn to_cstring(value: &str) -> Result<CString, String> {
    CString::new(value).map_err(|_| format!("interior NUL byte in mpv argument: {value:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    #[test]
    fn abi_constants_match_mpv_headers() {
        assert_eq!(MPV_RENDER_PARAM_INVALID, 0);
        assert_eq!(MPV_RENDER_PARAM_API_TYPE, 1);
        assert_eq!(MPV_RENDER_PARAM_OPENGL_INIT_PARAMS, 2);
        assert_eq!(MPV_RENDER_PARAM_OPENGL_FBO, 3);
        assert_eq!(MPV_RENDER_PARAM_FLIP_Y, 4);
        assert_eq!(MPV_RENDER_PARAM_ADVANCED_CONTROL, 10);
        assert_eq!(MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME, 12);
        assert_eq!(MPV_RENDER_PARAM_SW_SIZE, 17);
        assert_eq!(MPV_RENDER_PARAM_SW_FORMAT, 18);
        assert_eq!(MPV_RENDER_PARAM_SW_STRIDE, 19);
        assert_eq!(MPV_RENDER_PARAM_SW_POINTER, 20);
        assert_eq!(MPV_RENDER_PARAM_RENDERER, 23);

        assert_eq!(MPV_RENDER_UPDATE_FRAME, 1);

        assert_eq!(MPV_FORMAT_NONE, 0);
        assert_eq!(MPV_FORMAT_STRING, 1);
        assert_eq!(MPV_FORMAT_FLAG, 3);
        assert_eq!(MPV_FORMAT_INT64, 4);
        assert_eq!(MPV_FORMAT_DOUBLE, 5);

        assert_eq!(MPV_EVENT_NONE, 0);
        assert_eq!(MPV_EVENT_SHUTDOWN, 1);
        assert_eq!(MPV_EVENT_LOG_MESSAGE, 2);
        assert_eq!(MPV_EVENT_START_FILE, 6);
        assert_eq!(MPV_EVENT_END_FILE, 7);
        assert_eq!(MPV_EVENT_FILE_LOADED, 8);
        assert_eq!(MPV_EVENT_VIDEO_RECONFIG, 17);
        assert_eq!(MPV_EVENT_SEEK, 20);
        assert_eq!(MPV_EVENT_PLAYBACK_RESTART, 21);
        assert_eq!(MPV_EVENT_PROPERTY_CHANGE, 22);

        assert_eq!(MPV_END_FILE_REASON_EOF, 0);
        assert_eq!(MPV_END_FILE_REASON_STOP, 2);
        assert_eq!(MPV_END_FILE_REASON_QUIT, 3);
        assert_eq!(MPV_END_FILE_REASON_ERROR, 4);
        assert_eq!(MPV_END_FILE_REASON_REDIRECT, 5);
    }

    #[test]
    fn abi_struct_layouts_match_c_headers() {
        let ptr_size = size_of::<*mut c_void>();
        assert_eq!(size_of::<MpvOpenglFbo>(), 4 * size_of::<c_int>());
        assert_eq!(offset_of!(MpvOpenglFbo, fbo), 0);
        assert_eq!(offset_of!(MpvOpenglFbo, w), size_of::<c_int>());
        assert_eq!(offset_of!(MpvOpenglFbo, h), 2 * size_of::<c_int>());
        assert_eq!(
            offset_of!(MpvOpenglFbo, internal_format),
            3 * size_of::<c_int>()
        );

        assert_eq!(size_of::<MpvOpenglInitParams>(), 2 * ptr_size);
        assert_eq!(offset_of!(MpvOpenglInitParams, get_proc_address), 0);
        assert_eq!(
            offset_of!(MpvOpenglInitParams, get_proc_address_ctx),
            ptr_size
        );

        assert_eq!(size_of::<MpvRenderParam>(), 2 * ptr_size);
        assert_eq!(offset_of!(MpvRenderParam, param_type), 0);
        assert_eq!(offset_of!(MpvRenderParam, data), ptr_size);

        assert_eq!(size_of::<MpvEventStartFile>(), size_of::<i64>());

        assert_eq!(offset_of!(MpvEvent, event_id), 0);
        assert_eq!(offset_of!(MpvEvent, error), size_of::<c_int>());
        assert_eq!(offset_of!(MpvEvent, reply_userdata), 8);
        assert_eq!(offset_of!(MpvEvent, data), 16);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<MpvEvent>(), 24);

        assert_eq!(offset_of!(MpvEventProperty, name), 0);
        assert_eq!(offset_of!(MpvEventProperty, format), ptr_size);
        assert_eq!(offset_of!(MpvEventProperty, data), 2 * ptr_size);
        assert_eq!(size_of::<MpvEventProperty>(), 3 * ptr_size);

        assert_eq!(offset_of!(MpvEventEndFile, reason), 0);
        assert_eq!(offset_of!(MpvEventEndFile, error), 4);
        assert_eq!(offset_of!(MpvEventEndFile, playlist_entry_id), 8);
        assert_eq!(offset_of!(MpvEventEndFile, playlist_insert_id), 16);
        assert_eq!(offset_of!(MpvEventEndFile, playlist_insert_num_entries), 24);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<MpvEventEndFile>(), 32);

        assert_eq!(align_of::<MpvEventLogMessage>(), ptr_size);
        assert_eq!(offset_of!(MpvEventLogMessage, prefix), 0);
        assert_eq!(offset_of!(MpvEventLogMessage, level), ptr_size);
        assert_eq!(offset_of!(MpvEventLogMessage, text), 2 * ptr_size);
        assert_eq!(offset_of!(MpvEventLogMessage, log_level), 3 * ptr_size);
        assert_eq!(size_of::<MpvEventLogMessage>(), 4 * ptr_size);
    }

    #[test]
    fn candidate_paths_include_platform_defaults() {
        let paths = MpvLib::candidate_library_paths();
        assert!(!paths.is_empty());

        #[cfg(target_os = "windows")]
        assert!(
            paths
                .iter()
                .any(|p| p == std::path::Path::new("libmpv-2.dll"))
        );

        #[cfg(target_os = "linux")]
        assert!(
            paths
                .iter()
                .any(|p| p == std::path::Path::new("libmpv.so.2"))
        );

        #[cfg(target_os = "macos")]
        assert!(
            paths
                .iter()
                .any(|p| p == std::path::Path::new("libmpv.2.dylib"))
        );
    }
}
