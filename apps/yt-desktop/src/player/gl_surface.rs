use std::ffi::{CStr, c_char, c_int, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;
use eframe::egui_glow;
use eframe::glow::{self, HasContext as _};
use parking_lot::Mutex;

use super::mpv_engine::MpvEngine;
use super::mpv_ffi::{
    MPV_RENDER_API_TYPE_OPENGL, MPV_RENDER_API_TYPE_SW, MPV_RENDER_PARAM_API_TYPE,
    MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME, MPV_RENDER_PARAM_FLIP_Y, MPV_RENDER_PARAM_INVALID,
    MPV_RENDER_PARAM_OPENGL_FBO, MPV_RENDER_PARAM_OPENGL_INIT_PARAMS, MPV_RENDER_PARAM_RENDERER,
    MPV_RENDER_PARAM_SW_FORMAT, MPV_RENDER_PARAM_SW_POINTER, MPV_RENDER_PARAM_SW_SIZE,
    MPV_RENDER_PARAM_SW_STRIDE, MPV_RENDER_RENDERER_GPU, MPV_RENDER_UPDATE_FRAME, MpvHandle,
    MpvLib, MpvOpenglFbo, MpvOpenglInitParams, MpvRenderContext, MpvRenderParam,
};

type GetProcAddressFn = Arc<dyn Fn(&CStr) -> *const c_void + Send + Sync>;

struct UpdateCallbackCtx {
    needs_render: Arc<AtomicBool>,
    video_visible: Arc<AtomicBool>,
    egui_ctx: egui::Context,
}

unsafe extern "C" fn mpv_render_update_cb(cb_ctx: *mut c_void) {
    if cb_ctx.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let ctx = unsafe { &*cb_ctx.cast::<UpdateCallbackCtx>() };
        ctx.needs_render.store(true, Ordering::Release);
        if ctx.video_visible.load(Ordering::Acquire) {
            ctx.egui_ctx.request_repaint();
        }
    }));
}

unsafe extern "C" fn gl_get_proc_address(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    if ctx.is_null() || name.is_null() {
        return std::ptr::null_mut();
    }
    catch_unwind(AssertUnwindSafe(|| {
        let func = unsafe { &*ctx.cast::<GetProcAddressFn>() };
        let c_name = unsafe { CStr::from_ptr(name) };
        func(c_name).cast_mut()
    }))
    .unwrap_or(std::ptr::null_mut())
}

struct GlInner {
    lib: Arc<MpvLib>,
    render_ctx: *mut MpvRenderContext,
    update_cb_ptr: *mut UpdateCallbackCtx,
    get_proc_ptr: *mut GetProcAddressFn,
    needs_render: Arc<AtomicBool>,
    fbo: Option<glow::Framebuffer>,
    texture: Option<glow::Texture>,
    egui_tex_id: Option<egui::TextureId>,
    texture_registered: bool,
    fbo_w: i32,
    fbo_h: i32,
    rendered_any: bool,
}

// SAFETY: `GlInner` is always guarded by a `Mutex` and OpenGL / `mpv_render_*` calls
// occur strictly on the main GL thread inside `new`, `PaintCallback`, and `shutdown`.
unsafe impl Send for GlInner {}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Arc<Mutex<GlInner>>>();
};

struct GlBackend {
    inner: Arc<Mutex<GlInner>>,
    video_visible: Arc<AtomicBool>,
}

impl GlBackend {
    fn try_new(
        gl: &glow::Context,
        get_proc_address: GetProcAddressFn,
        egui_ctx: egui::Context,
        lib: Arc<MpvLib>,
        mpv_handle: *mut MpvHandle,
    ) -> Result<Self, String> {
        let get_proc_ptr = Box::into_raw(Box::new(get_proc_address));
        let mut render_ctx: *mut MpvRenderContext = std::ptr::null_mut();

        let mut opengl_init = MpvOpenglInitParams {
            get_proc_address: Some(gl_get_proc_address),
            get_proc_address_ctx: get_proc_ptr.cast::<c_void>(),
        };

        let mut params_with_renderer = [
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_API_TYPE,
                data: MPV_RENDER_API_TYPE_OPENGL
                    .as_ptr()
                    .cast_mut()
                    .cast::<c_void>(),
            },
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: std::ptr::from_mut(&mut opengl_init).cast::<c_void>(),
            },
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_RENDERER,
                data: MPV_RENDER_RENDERER_GPU.as_ptr().cast_mut().cast::<c_void>(),
            },
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];

        let mut rc = unsafe {
            (lib.mpv_render_context_create)(
                &mut render_ctx,
                mpv_handle,
                params_with_renderer.as_mut_ptr(),
            )
        };

        if rc < 0 {
            // Older libmpv 2.x builds without MPV_RENDER_PARAM_RENDERER default to "gpu".
            let mut params_compat = [
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_API_TYPE,
                    data: MPV_RENDER_API_TYPE_OPENGL
                        .as_ptr()
                        .cast_mut()
                        .cast::<c_void>(),
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                    data: std::ptr::from_mut(&mut opengl_init).cast::<c_void>(),
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_INVALID,
                    data: std::ptr::null_mut(),
                },
            ];
            rc = unsafe {
                (lib.mpv_render_context_create)(
                    &mut render_ctx,
                    mpv_handle,
                    params_compat.as_mut_ptr(),
                )
            };
        }

        if rc < 0 || render_ctx.is_null() {
            unsafe { drop(Box::from_raw(get_proc_ptr)) };
            return Err(format!(
                "mpv_render_context_create (OpenGL) failed: {} ({rc})",
                lib.error_string(rc)
            ));
        }

        let (fbo, texture) = match create_fbo_and_texture(gl, 16, 16) {
            Ok(pair) => pair,
            Err(err) => {
                unsafe {
                    (lib.mpv_render_context_free)(render_ctx);
                    drop(Box::from_raw(get_proc_ptr));
                }
                return Err(err);
            }
        };

        let needs_render = Arc::new(AtomicBool::new(true));
        let video_visible = Arc::new(AtomicBool::new(true));
        let update_cb_ptr = Box::into_raw(Box::new(UpdateCallbackCtx {
            needs_render: Arc::clone(&needs_render),
            video_visible: Arc::clone(&video_visible),
            egui_ctx,
        }));

        unsafe {
            (lib.mpv_render_context_set_update_callback)(
                render_ctx,
                Some(mpv_render_update_cb),
                update_cb_ptr.cast::<c_void>(),
            );
        }

        Ok(Self {
            inner: Arc::new(Mutex::new(GlInner {
                lib,
                render_ctx,
                update_cb_ptr,
                get_proc_ptr,
                needs_render,
                fbo: Some(fbo),
                texture: Some(texture),
                egui_tex_id: None,
                texture_registered: false,
                fbo_w: 16,
                fbo_h: 16,
                rendered_any: false,
            })),
            video_visible,
        })
    }

    fn set_video_visible(&self, visible: bool) {
        self.video_visible.store(visible, Ordering::Release);
    }

    fn paint_video(
        &mut self,
        ui: &mut egui::Ui,
        frame: &mut eframe::Frame,
        rect: egui::Rect,
        corner_radius: f32,
        native_video_size: (i64, i64),
    ) -> bool {
        if !rect.is_positive() || rect.width() < 1.0 || rect.height() < 1.0 {
            return false;
        }

        let (paint_rect, phys_w, phys_h) =
            snap_rect_to_physical_pixels(rect, ui.ctx().pixels_per_point());
        let (target_w, target_h) =
            compute_target_fbo_size(phys_w, phys_h, native_video_size, 7680, 4320);

        let tex_id = {
            let mut inner = self.inner.lock();
            if inner.render_ctx.is_null() {
                return false;
            }
            if let Some(id) = inner.egui_tex_id {
                id
            } else if let Some(tex) = inner.texture {
                let id = frame.register_native_glow_texture(tex);
                inner.egui_tex_id = Some(id);
                inner.texture_registered = true;
                id
            } else {
                return false;
            }
        };

        let inner_arc = Arc::clone(&self.inner);
        let callback = egui::PaintCallback {
            rect: paint_rect,
            callback: Arc::new(egui_glow::CallbackFn::new(move |_info, painter| {
                render_gl_frame(&inner_arc, painter, target_w, target_h);
            })),
        };
        ui.painter().add(callback);

        // FLIP_Y = 0 renders top-down into the FBO texture (row 0 = top of frame = v = 0.0),
        // matching egui's top-left (0,0) to bottom-right (1,1) UV mapping.
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        let rounding = egui::CornerRadius::same(corner_radius.clamp(0.0, 255.0).round() as u8);
        ui.painter().add(
            egui::epaint::RectShape::filled(paint_rect, rounding, egui::Color32::WHITE)
                .with_texture(tex_id, uv),
        );

        true
    }

    fn shutdown(&mut self, gl: Option<&glow::Context>) {
        shutdown_gl_inner(&self.inner, gl);
    }

    fn shrink_fbo_if_large(&mut self, ui: &mut egui::Ui) {
        let needs_shrink = {
            let inner = self.inner.lock();
            !inner.render_ctx.is_null() && (inner.fbo_w > 16 || inner.fbo_h > 16)
        };
        if !needs_shrink {
            return;
        }
        let inner_arc = Arc::clone(&self.inner);
        let cb_rect = egui::Rect::from_min_size(ui.clip_rect().min, egui::vec2(1.0, 1.0));
        ui.painter().add(egui::PaintCallback {
            rect: cb_rect,
            callback: Arc::new(egui_glow::CallbackFn::new(move |_info, painter| {
                let mut inner = inner_arc.lock();
                let (Some(fbo), Some(tex)) = (inner.fbo, inner.texture) else {
                    return;
                };
                if inner.fbo_w <= 16 && inner.fbo_h <= 16 {
                    return;
                }
                let gl = painter.gl();
                unsafe {
                    gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                    gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        glow::RGBA8 as i32,
                        16,
                        16,
                        0,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(None),
                    );
                    gl.bind_texture(glow::TEXTURE_2D, None);
                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                    gl.framebuffer_texture_2d(
                        glow::FRAMEBUFFER,
                        glow::COLOR_ATTACHMENT0,
                        glow::TEXTURE_2D,
                        Some(tex),
                        0,
                    );
                    gl.bind_framebuffer(glow::FRAMEBUFFER, painter.intermediate_fbo());
                }
                inner.fbo_w = 16;
                inner.fbo_h = 16;
            })),
        });
    }

    fn take_gl_cleanup(&mut self) -> Arc<Mutex<GlInner>> {
        Arc::clone(&self.inner)
    }

    fn has_rendered_frame(&self) -> bool {
        self.inner.lock().rendered_any
    }
}

fn create_fbo_and_texture(
    gl: &glow::Context,
    w: i32,
    h: i32,
) -> Result<(glow::Framebuffer, glow::Texture), String> {
    unsafe {
        let fbo = gl
            .create_framebuffer()
            .map_err(|e| format!("gl.create_framebuffer failed: {e}"))?;
        let tex = match gl.create_texture() {
            Ok(t) => t,
            Err(e) => {
                gl.delete_framebuffer(fbo);
                return Err(format!("gl.create_texture failed: {e}"));
            }
        };

        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            w,
            h,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        gl.bind_texture(glow::TEXTURE_2D, None);

        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(tex),
            0,
        );
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        if status != glow::FRAMEBUFFER_COMPLETE {
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(fbo);
            gl.delete_texture(tex);
            return Err(format!("OpenGL FBO incomplete (status 0x{status:x})"));
        }

        gl.viewport(0, 0, w, h);
        gl.clear_color(0.0, 0.0, 0.0, 1.0);
        gl.clear(glow::COLOR_BUFFER_BIT);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);

        Ok((fbo, tex))
    }
}

fn snap_rect_to_physical_pixels(rect: egui::Rect, ppp: f32) -> (egui::Rect, i32, i32) {
    let safe_ppp = if ppp.is_finite() && ppp > 0.0 {
        ppp
    } else {
        1.0
    };
    let min_x = (rect.min.x * safe_ppp).round();
    let min_y = (rect.min.y * safe_ppp).round();
    let max_x = (rect.max.x * safe_ppp).round().max(min_x + 1.0);
    let max_y = (rect.max.y * safe_ppp).round().max(min_y + 1.0);
    let snapped = egui::Rect::from_min_max(
        egui::pos2(min_x / safe_ppp, min_y / safe_ppp),
        egui::pos2(max_x / safe_ppp, max_y / safe_ppp),
    );
    (snapped, (max_x - min_x) as i32, (max_y - min_y) as i32)
}

fn compute_target_fbo_size(
    phys_w: i32,
    phys_h: i32,
    native_video_size: (i64, i64),
    max_w: i32,
    max_h: i32,
) -> (i32, i32) {
    let mut raw_w = (phys_w as f32).max(16.0);
    let mut raw_h = (phys_h as f32).max(16.0);
    let (native_w, native_h) = native_video_size;
    if native_w > 0 && native_h > 0 {
        let fit_scale = (raw_w / native_w as f32).min(raw_h / native_h as f32);
        if fit_scale > 1.0 {
            raw_w = (raw_w / fit_scale).round();
            raw_h = (raw_h / fit_scale).round();
        }
    }
    let max_wf = max_w as f32;
    let max_hf = max_h as f32;
    if raw_w > max_wf || raw_h > max_hf {
        let cap = (max_wf / raw_w).min(max_hf / raw_h);
        raw_w = (raw_w * cap).round();
        raw_h = (raw_h * cap).round();
    }
    ((raw_w as i32).clamp(16, max_w), (raw_h as i32).clamp(16, max_h))
}

fn shutdown_gl_inner(inner_arc: &Mutex<GlInner>, gl: Option<&glow::Context>) {
    let mut inner = inner_arc.lock();
    if !inner.render_ctx.is_null() {
        let ctx = inner.render_ctx;
        inner.render_ctx = std::ptr::null_mut();
        unsafe {
            (inner.lib.mpv_render_context_set_update_callback)(ctx, None, std::ptr::null_mut());
            (inner.lib.mpv_render_context_free)(ctx);
        }
    }

    if !inner.update_cb_ptr.is_null() {
        let ptr = inner.update_cb_ptr;
        inner.update_cb_ptr = std::ptr::null_mut();
        unsafe { drop(Box::from_raw(ptr)) };
    }

    if !inner.get_proc_ptr.is_null() {
        let ptr = inner.get_proc_ptr;
        inner.get_proc_ptr = std::ptr::null_mut();
        unsafe { drop(Box::from_raw(ptr)) };
    }

    if let Some(fbo) = inner.fbo.take()
        && let Some(gl) = gl
    {
        unsafe { gl.delete_framebuffer(fbo) };
    }

    // Release backing GPU storage before dropping handle; if already registered with
    // egui_glow, shrink to 16x16 so egui_glow retains a valid minimal handle until exit.
    if let Some(tex) = inner.texture.take()
        && let Some(gl) = gl
    {
        unsafe {
            if inner.texture_registered {
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA8 as i32,
                    16,
                    16,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(None),
                );
                gl.bind_texture(glow::TEXTURE_2D, None);
            } else {
                gl.delete_texture(tex);
            }
        }
    }
    inner.fbo_w = 16;
    inner.fbo_h = 16;
    inner.egui_tex_id = None;
}

fn render_gl_frame(
    inner_arc: &Mutex<GlInner>,
    painter: &egui_glow::Painter,
    target_w: i32,
    target_h: i32,
) {
    let mut inner = inner_arc.lock();
    if inner.render_ctx.is_null() {
        return;
    }
    let (Some(fbo), Some(tex)) = (inner.fbo, inner.texture) else {
        return;
    };

    let resized = inner.fbo_w != target_w || inner.fbo_h != target_h;
    let _ = inner.needs_render.swap(false, Ordering::AcqRel);
    let update_flags = unsafe { (inner.lib.mpv_render_context_update)(inner.render_ctx) };
    let has_new_frame = (update_flags & MPV_RENDER_UPDATE_FRAME) != 0;
    let should_render = has_new_frame || resized || !inner.rendered_any;

    if !should_render {
        return;
    }

    let gl = painter.gl();
    unsafe {
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::BLEND);
        gl.bind_vertex_array(None);
        gl.use_program(None);
        gl.bind_buffer(glow::ARRAY_BUFFER, None);
        gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, None);

        if resized {
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                target_w,
                target_h,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);

            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(tex),
                0,
            );
            gl.viewport(0, 0, target_w, target_h);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.bind_framebuffer(glow::FRAMEBUFFER, painter.intermediate_fbo());

            inner.fbo_w = target_w;
            inner.fbo_h = target_h;
        }

        let mut mpv_fbo = MpvOpenglFbo {
            fbo: fbo.0.get() as c_int,
            w: target_w,
            h: target_h,
            internal_format: glow::RGBA8 as c_int,
        };
        // FLIP_Y = 0 draws top-of-video at GL y = 0 (texture v = 0.0), matching egui UVs.
        let mut flip_y: c_int = 0;
        let mut block_for_target_time: c_int = 0;
        let mut params = [
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_OPENGL_FBO,
                data: std::ptr::from_mut(&mut mpv_fbo).cast::<c_void>(),
            },
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_FLIP_Y,
                data: std::ptr::from_mut(&mut flip_y).cast::<c_void>(),
            },
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: std::ptr::from_mut(&mut block_for_target_time).cast::<c_void>(),
            },
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];

        let rc = (inner.lib.mpv_render_context_render)(inner.render_ctx, params.as_mut_ptr());
        gl.bind_framebuffer(glow::FRAMEBUFFER, painter.intermediate_fbo());
        if has_new_frame {
            (inner.lib.mpv_render_context_report_swap)(inner.render_ctx);
        }

        if rc >= 0 {
            inner.rendered_any = true;
        } else {
            tracing::warn!(
                "mpv_render_context_render (OpenGL) failed: {}",
                inner.lib.error_string(rc)
            );
        }
    }
}

#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct Align64([u8; 64]);

struct AlignedBuffer {
    blocks: Vec<Align64>,
}

impl AlignedBuffer {
    fn new() -> Self {
        Self { blocks: Vec::new() }
    }

    fn ensure_len(&mut self, bytes: usize) {
        let needed_blocks = bytes.div_ceil(64);
        if self.blocks.len() < needed_blocks {
            self.blocks.resize(needed_blocks, Align64([0u8; 64]));
        }
    }

    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.blocks.as_mut_ptr().cast::<u8>()
    }

    fn as_bytes(&self, len: usize) -> &[u8] {
        let total = self.blocks.len() * 64;
        debug_assert!(len <= total);
        unsafe { std::slice::from_raw_parts(self.blocks.as_ptr().cast::<u8>(), len.min(total)) }
    }
}

fn build_sw_color_image(
    bytes: &[u8],
    target_w: usize,
    target_h: usize,
    stride: usize,
) -> egui::ColorImage {
    let mut pixels = Vec::with_capacity(target_w * target_h);
    for y in 0..target_h {
        let row = &bytes[y * stride..y * stride + target_w * 4];
        for px in row.as_chunks::<4>().0 {
            pixels.push(egui::Color32::from_rgb(px[0], px[1], px[2]));
        }
    }
    egui::ColorImage::new([target_w, target_h], pixels)
}

struct SwBackend {
    lib: Arc<MpvLib>,
    render_ctx: *mut MpvRenderContext,
    update_cb_ptr: *mut UpdateCallbackCtx,
    needs_render: Arc<AtomicBool>,
    video_visible: Arc<AtomicBool>,
    buffer: AlignedBuffer,
    frame_image: Option<Arc<egui::ColorImage>>,
    texture: Option<egui::TextureHandle>,
    last_w: usize,
    last_h: usize,
    rendered_any: bool,
}

impl SwBackend {
    fn new(
        egui_ctx: egui::Context,
        lib: Arc<MpvLib>,
        mpv_handle: *mut MpvHandle,
    ) -> Result<Self, String> {
        let mut render_ctx: *mut MpvRenderContext = std::ptr::null_mut();
        let mut params = [
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_API_TYPE,
                data: MPV_RENDER_API_TYPE_SW.as_ptr().cast_mut().cast::<c_void>(),
            },
            MpvRenderParam {
                param_type: MPV_RENDER_PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];

        let rc = unsafe {
            (lib.mpv_render_context_create)(&mut render_ctx, mpv_handle, params.as_mut_ptr())
        };
        if rc < 0 || render_ctx.is_null() {
            return Err(format!(
                "mpv_render_context_create (SW) failed: {} ({rc})",
                lib.error_string(rc)
            ));
        }

        let needs_render = Arc::new(AtomicBool::new(true));
        let video_visible = Arc::new(AtomicBool::new(true));
        let update_cb_ptr = Box::into_raw(Box::new(UpdateCallbackCtx {
            needs_render: Arc::clone(&needs_render),
            video_visible: Arc::clone(&video_visible),
            egui_ctx,
        }));

        unsafe {
            (lib.mpv_render_context_set_update_callback)(
                render_ctx,
                Some(mpv_render_update_cb),
                update_cb_ptr.cast::<c_void>(),
            );
        }

        Ok(Self {
            lib,
            render_ctx,
            update_cb_ptr,
            needs_render,
            video_visible,
            buffer: AlignedBuffer::new(),
            frame_image: None,
            texture: None,
            last_w: 0,
            last_h: 0,
            rendered_any: false,
        })
    }

    fn set_video_visible(&self, visible: bool) {
        self.video_visible.store(visible, Ordering::Release);
    }

    fn paint_video(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        corner_radius: f32,
        native_video_size: (i64, i64),
    ) -> bool {
        if self.render_ctx.is_null()
            || !rect.is_positive()
            || rect.width() < 1.0
            || rect.height() < 1.0
        {
            return false;
        }

        let (paint_rect, phys_w, phys_h) =
            snap_rect_to_physical_pixels(rect, ui.ctx().pixels_per_point());
        let (tw, th) = compute_target_fbo_size(
            phys_w,
            phys_h,
            native_video_size,
            3840,
            2160,
        );
        let target_w = tw as usize;
        let target_h = th as usize;
        let resized = target_w != self.last_w || target_h != self.last_h;

        let _ = self.needs_render.swap(false, Ordering::AcqRel);
        let update_flags = unsafe { (self.lib.mpv_render_context_update)(self.render_ctx) };
        let has_new_frame = (update_flags & MPV_RENDER_UPDATE_FRAME) != 0;

        if has_new_frame || resized || self.texture.is_none() {
            let stride: usize = (target_w * 4 + 63) & !63;
            let total_bytes = stride * target_h;
            self.buffer.ensure_len(total_bytes);

            let mut sw_size: [c_int; 2] = [target_w as c_int, target_h as c_int];
            let mut sw_stride: usize = stride;
            let mut block_for_target_time: c_int = 0;
            let sw_format = c"rgb0";

            let mut params = [
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_SW_SIZE,
                    data: sw_size.as_mut_ptr().cast::<c_void>(),
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_SW_FORMAT,
                    data: sw_format.as_ptr().cast_mut().cast::<c_void>(),
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_SW_STRIDE,
                    data: std::ptr::from_mut(&mut sw_stride).cast::<c_void>(),
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_SW_POINTER,
                    data: self.buffer.as_mut_ptr().cast::<c_void>(),
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                    data: std::ptr::from_mut(&mut block_for_target_time).cast::<c_void>(),
                },
                MpvRenderParam {
                    param_type: MPV_RENDER_PARAM_INVALID,
                    data: std::ptr::null_mut(),
                },
            ];

            let rc = unsafe {
                (self.lib.mpv_render_context_render)(self.render_ctx, params.as_mut_ptr())
            };
            if has_new_frame {
                unsafe { (self.lib.mpv_render_context_report_swap)(self.render_ctx) };
            }

            if rc >= 0 {
                let bytes = self.buffer.as_bytes(total_bytes);
                let target_res = [target_w, target_h];
                let img_arc = match &mut self.frame_image {
                    Some(arc) if arc.resolution() == target_res => {
                        if let Some(img) = Arc::get_mut(arc) {
                            for (y, dst_row) in img.pixels_mut().chunks_exact_mut(target_w).enumerate() {
                                let src_row = &bytes[y * stride..y * stride + target_w * 4];
                                for (out, px) in dst_row.iter_mut().zip(src_row.as_chunks::<4>().0) {
                                    *out = egui::Color32::from_rgb(px[0], px[1], px[2]);
                                }
                            }
                            Arc::clone(arc)
                        } else {
                            let fresh = Arc::new(build_sw_color_image(bytes, target_w, target_h, stride));
                            *arc = Arc::clone(&fresh);
                            fresh
                        }
                    }
                    slot => {
                        let fresh = Arc::new(build_sw_color_image(bytes, target_w, target_h, stride));
                        *slot = Some(Arc::clone(&fresh));
                        fresh
                    }
                };
                let image_data = egui::ImageData::Color(img_arc);
                if let Some(handle) = self.texture.as_mut() {
                    handle.set(image_data, egui::TextureOptions::LINEAR);
                } else {
                    self.texture = Some(ui.ctx().load_texture(
                        "mpv-sw-frame",
                        image_data,
                        egui::TextureOptions::LINEAR,
                    ));
                }
                self.last_w = target_w;
                self.last_h = target_h;
                self.rendered_any = true;
            } else {
                tracing::warn!(
                    "mpv_render_context_render (SW) failed: {}",
                    self.lib.error_string(rc)
                );
            }
        }

        if let Some(handle) = self.texture.as_ref() {
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            let rounding = egui::CornerRadius::same(corner_radius.clamp(0.0, 255.0).round() as u8);
            ui.painter().add(
                egui::epaint::RectShape::filled(paint_rect, rounding, egui::Color32::WHITE)
                    .with_texture(handle.id(), uv),
            );
            return true;
        }

        false
    }

    fn shutdown(&mut self) {
        if !self.render_ctx.is_null() {
            let ctx = self.render_ctx;
            self.render_ctx = std::ptr::null_mut();
            unsafe {
                (self.lib.mpv_render_context_set_update_callback)(ctx, None, std::ptr::null_mut());
                (self.lib.mpv_render_context_free)(ctx);
            }
        }
        if !self.update_cb_ptr.is_null() {
            let ptr = self.update_cb_ptr;
            self.update_cb_ptr = std::ptr::null_mut();
            unsafe { drop(Box::from_raw(ptr)) };
        }
        self.frame_image = None;
        self.texture = None;
    }
}

enum SurfaceBackend {
    OpenGl(GlBackend),
    Software(SwBackend),
    Disposed,
}

pub struct MpvSurface {
    backend: SurfaceBackend,
}

pub type GlProcLoader =
    Arc<dyn Fn(&std::ffi::CStr) -> *const std::ffi::c_void + Send + Sync>;

impl MpvSurface {
    pub fn new_from_parts(
        gl: Option<&Arc<glow::Context>>,
        get_proc_address: Option<&GlProcLoader>,
        egui_ctx: egui::Context,
        engine: &MpvEngine,
    ) -> Result<Self, String> {
        let mpv_handle = engine.raw_handle();
        if mpv_handle.is_null() {
            return Err("MpvEngine handle is null".to_owned());
        }

        let lib = Arc::clone(engine.lib());

        if let (Some(gl), Some(get_proc_address)) = (gl, get_proc_address) {
            match GlBackend::try_new(
                gl,
                Arc::clone(get_proc_address),
                egui_ctx.clone(),
                Arc::clone(&lib),
                mpv_handle,
            ) {
                Ok(gl_backend) => {
                    tracing::info!("MpvSurface initialized with OpenGL FBO backend");
                    return Ok(Self {
                        backend: SurfaceBackend::OpenGl(gl_backend),
                    });
                }
                Err(err) => {
                    tracing::warn!(
                        "MpvSurface OpenGL backend unavailable ({err}); falling back to software renderer"
                    );
                }
            }
        } else {
            tracing::warn!(
                "eframe glow context or get_proc_address unavailable; falling back to software renderer"
            );
        }

        let sw_backend = SwBackend::new(egui_ctx, lib, mpv_handle)?;
        tracing::info!("MpvSurface initialized with software fallback backend");
        Ok(Self {
            backend: SurfaceBackend::Software(sw_backend),
        })
    }

    pub fn set_video_visible(&self, visible: bool) {
        match &self.backend {
            SurfaceBackend::OpenGl(gl) => gl.set_video_visible(visible),
            SurfaceBackend::Software(sw) => sw.set_video_visible(visible),
            SurfaceBackend::Disposed => {}
        }
    }

    pub fn paint_video(
        &mut self,
        ui: &mut egui::Ui,
        frame: &mut eframe::Frame,
        rect: egui::Rect,
        corner_radius: f32,
        native_video_size: (i64, i64),
    ) -> bool {
        match &mut self.backend {
            SurfaceBackend::OpenGl(gl) => {
                gl.paint_video(ui, frame, rect, corner_radius, native_video_size)
            }
            SurfaceBackend::Software(sw) => {
                sw.paint_video(ui, rect, corner_radius, native_video_size)
            }
            SurfaceBackend::Disposed => false,
        }
    }

    pub fn shutdown(&mut self, gl: Option<&glow::Context>) {
        match &mut self.backend {
            SurfaceBackend::OpenGl(gl_backend) => gl_backend.shutdown(gl),
            SurfaceBackend::Software(sw_backend) => sw_backend.shutdown(),
            SurfaceBackend::Disposed => {}
        }
        self.backend = SurfaceBackend::Disposed;
    }

    pub fn shrink_if_hidden(&mut self, ui: &mut egui::Ui) {
        match &mut self.backend {
            SurfaceBackend::OpenGl(gl_backend) => gl_backend.shrink_fbo_if_large(ui),
            SurfaceBackend::Software(sw_backend) => {
                sw_backend.buffer.blocks.clear();
                sw_backend.buffer.blocks.shrink_to_fit();
                sw_backend.frame_image = None;
                sw_backend.texture = None;
                sw_backend.last_w = 0;
                sw_backend.last_h = 0;
            }
            SurfaceBackend::Disposed => {}
        }
    }

    pub fn schedule_shutdown_with_engine(
        mut self,
        mut engine: MpvEngine,
        ui: &mut egui::Ui,
        on_done: impl FnOnce() + Send + 'static,
    ) {
        let backend = std::mem::replace(&mut self.backend, SurfaceBackend::Disposed);
        match backend {
            SurfaceBackend::OpenGl(mut gl_backend) => {
                let inner_arc = gl_backend.take_gl_cleanup();
                let state = Mutex::new(Some((inner_arc, engine, on_done)));
                let cb_rect = egui::Rect::from_min_size(ui.clip_rect().min, egui::vec2(1.0, 1.0));
                ui.painter().add(egui::PaintCallback {
                    rect: cb_rect,
                    callback: Arc::new(egui_glow::CallbackFn::new(move |_info, painter| {
                        let Some((inner_arc, mut eng, done_cb)) = state.lock().take() else {
                            return;
                        };
                        shutdown_gl_inner(&inner_arc, Some(painter.gl()));
                        let _ = std::thread::Builder::new()
                            .name("mpv-teardown".to_owned())
                            .spawn(move || {
                                eng.shutdown();
                                done_cb();
                            });
                    })),
                });
            }
            SurfaceBackend::Software(mut sw_backend) => {
                sw_backend.shutdown();
                let _ = std::thread::Builder::new()
                    .name("mpv-teardown".to_owned())
                    .spawn(move || {
                        engine.shutdown();
                        on_done();
                    });
            }
            SurfaceBackend::Disposed => {
                engine.shutdown();
                on_done();
            }
        }
    }

    #[allow(dead_code)]
    pub fn backend_name(&self) -> &'static str {
        match &self.backend {
            SurfaceBackend::OpenGl(_) => "opengl",
            SurfaceBackend::Software(_) => "software",
            SurfaceBackend::Disposed => "disposed",
        }
    }

    #[allow(dead_code)]
    pub fn has_rendered_frame(&self) -> bool {
        match &self.backend {
            SurfaceBackend::OpenGl(gl) => gl.has_rendered_frame(),
            SurfaceBackend::Software(sw) => sw.rendered_any,
            SurfaceBackend::Disposed => false,
        }
    }
}

impl Drop for MpvSurface {
    fn drop(&mut self) {
        match &mut self.backend {
            SurfaceBackend::OpenGl(gl_backend) => {
                let mut inner = gl_backend.inner.lock();
                if !inner.render_ctx.is_null() {
                    tracing::warn!(
                        "MpvSurface (OpenGL) dropped before shutdown(); clearing callback only"
                    );
                    unsafe {
                        (inner.lib.mpv_render_context_set_update_callback)(
                            inner.render_ctx,
                            None,
                            std::ptr::null_mut(),
                        );
                    }
                    inner.render_ctx = std::ptr::null_mut();
                }
            }
            SurfaceBackend::Software(sw_backend) => sw_backend.shutdown(),
            SurfaceBackend::Disposed => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_rect_aligns_to_physical_pixels_for_fractional_dpi() {
        for ppp in [1.25_f32, 1.5, 1.75] {
            let rect = egui::Rect::from_min_max(egui::pos2(13.3, 27.7), egui::pos2(853.9, 500.2));
            let (snapped, phys_w, phys_h) = snap_rect_to_physical_pixels(rect, ppp);
            assert!(phys_w >= 1 && phys_h >= 1);
            assert!((snapped.min.x * ppp - (snapped.min.x * ppp).round()).abs() < 1e-4);
            assert!((snapped.min.y * ppp - (snapped.min.y * ppp).round()).abs() < 1e-4);
            assert!((snapped.max.x * ppp - (snapped.max.x * ppp).round()).abs() < 1e-4);
            assert!((snapped.max.y * ppp - (snapped.max.y * ppp).round()).abs() < 1e-4);
            assert!(((snapped.width() * ppp) - phys_w as f32).abs() < 1e-3);
            assert!(((snapped.height() * ppp) - phys_h as f32).abs() < 1e-3);
        }
    }

    #[test]
    fn compute_target_fbo_size_respects_native_and_max_caps() {
        assert_eq!(compute_target_fbo_size(1280, 720, (0, 0), 7680, 4320), (1280, 720));
        assert_eq!(compute_target_fbo_size(1920, 1080, (640, 360), 7680, 4320), (640, 360));
        assert_eq!(compute_target_fbo_size(1920, 1080, (3840, 2160), 7680, 4320), (1920, 1080));
        assert_eq!(compute_target_fbo_size(3840, 2160, (3840, 2160), 3840, 2160), (3840, 2160));
        assert_eq!(compute_target_fbo_size(7680, 4320, (7680, 4320), 7680, 4320), (7680, 4320));
        assert_eq!(compute_target_fbo_size(7680, 4320, (7680, 4320), 3840, 2160), (3840, 2160));
        assert_eq!(compute_target_fbo_size(4, 4, (0, 0), 3840, 2160), (16, 16));
    }
}
