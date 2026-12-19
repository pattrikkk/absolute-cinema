// SPDX-License-Identifier: GPL-3.0-only
//! Draws mpv frames straight into Slint's OpenGL back buffer, underneath the UI.
//! One GL context, one swap per frame: no second window, no webview, no copies.

use crate::mpv::{self, Api, OpenGlFbo, OpenGlInitParams, RenderCtx, RenderParam};
use glow::HasContext;
use slint::ComponentHandle;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};

type GetProcAddress<'a> = &'a dyn Fn(&CStr) -> *const c_void;

pub struct VideoRenderer {
    api: &'static Api,
    ctx: RenderCtx,
    gl: glow::Context,
}

static REDRAW_PENDING: AtomicBool = AtomicBool::new(false);
/// New video frames drawn since the last file started loading.
pub static NEW_FRAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Called by mpv on its own thread whenever a new frame is ready.
/// Coalesces into at most one pending redraw request on the UI thread.
unsafe extern "C" fn on_mpv_update(_: *mut c_void) {
    if REDRAW_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = slint::invoke_from_event_loop(|| {
        REDRAW_PENDING.store(false, Ordering::Release);
        crate::with_ui(|ui| ui.window().request_redraw());
    });
}

unsafe extern "C" fn proc_address_trampoline(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    let f = unsafe { &*(ctx as *const GetProcAddress) };
    f(unsafe { CStr::from_ptr(name) }) as *mut c_void
}

impl VideoRenderer {
    /// Must run on the rendering thread with Slint's GL context current.
    pub fn new(player: &mpv::Player, get_proc_address: GetProcAddress) -> Result<Self, String> {
        let api = player.api;
        let gl = unsafe { glow::Context::from_loader_function_cstr(|s| get_proc_address(s)) };

        // mpv resolves all GL entry points inside render_context_create, so the
        // borrowed loader only has to outlive this call.
        let mut init = OpenGlInitParams {
            get_proc_address: Some(proc_address_trampoline),
            get_proc_address_ctx: &get_proc_address as *const GetProcAddress as *mut c_void,
        };
        let mut api_type = *b"opengl\0";
        let mut params = [
            RenderParam { kind: mpv::RENDER_PARAM_API_TYPE, data: api_type.as_mut_ptr().cast() },
            RenderParam { kind: mpv::RENDER_PARAM_OPENGL_INIT_PARAMS, data: (&mut init as *mut OpenGlInitParams).cast() },
            RenderParam { kind: mpv::RENDER_PARAM_INVALID, data: std::ptr::null_mut() },
        ];
        let mut ctx: RenderCtx = std::ptr::null_mut();
        let rc = unsafe { (api.render_context_create)(&mut ctx, player.handle, params.as_mut_ptr()) };
        if rc < 0 {
            return Err(format!("mpv_render_context_create: {}", api.error(rc)));
        }
        unsafe { (api.render_context_set_update_callback)(ctx, Some(on_mpv_update), std::ptr::null_mut()) };
        Ok(VideoRenderer { api, ctx, gl })
    }

    /// Renders the current video frame into the bound framebuffer, then puts
    /// back the GL state femtovg relies on.
    pub fn render(&mut self, width: u32, height: u32) {
        let gl = &self.gl;
        unsafe {
            let fb = gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING);
            let mut viewport = [0i32; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            let unpack_alignment = gl.get_parameter_i32(glow::UNPACK_ALIGNMENT);

            // MPV_RENDER_UPDATE_FRAME: a new video frame is to be drawn.
            if (self.api.render_context_update)(self.ctx) & 1 != 0 {
                NEW_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let mut fbo = OpenGlFbo { fbo: fb as c_int, w: width as c_int, h: height as c_int, internal_format: 0 };
            let mut flip: c_int = 1;
            // Never let mpv sleep on the UI thread waiting for a frame's display time.
            let mut block: c_int = 0;
            let mut params = [
                RenderParam { kind: mpv::RENDER_PARAM_OPENGL_FBO, data: (&mut fbo as *mut OpenGlFbo).cast() },
                RenderParam { kind: mpv::RENDER_PARAM_FLIP_Y, data: (&mut flip as *mut c_int).cast() },
                RenderParam { kind: mpv::RENDER_PARAM_BLOCK_FOR_TARGET_TIME, data: (&mut block as *mut c_int).cast() },
                RenderParam { kind: mpv::RENDER_PARAM_INVALID, data: std::ptr::null_mut() },
            ];
            (self.api.render_context_render)(self.ctx, params.as_mut_ptr());

            let fb = std::num::NonZeroU32::new(fb as u32).map(glow::NativeFramebuffer);
            gl.bind_framebuffer(glow::FRAMEBUFFER, fb);
            gl.viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
            gl.use_program(None);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, unpack_alignment);
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            gl.disable(glow::SCISSOR_TEST);
            gl.enable(glow::BLEND);
        }
    }

    pub fn report_swap(&self) {
        unsafe { (self.api.render_context_report_swap)(self.ctx) };
    }
}

impl Drop for VideoRenderer {
    fn drop(&mut self) {
        unsafe { (self.api.render_context_free)(self.ctx) };
    }
}
