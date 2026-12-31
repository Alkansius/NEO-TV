//! Zero-compile-time-link `libmpv.so.2` renderer embedded into `gtk4::GLArea`.
//!
//! When `libmpv.so.2` is installed at runtime (e.g. on NeoTV / `neotv-dev`), video renders
//! hardware-accelerated directly underneath the GTK4 OSD overlay.
//! When `libmpv.so.2` is absent (e.g. older dev containers without `mpv-libs`), `VideoBackend`
//! gracefully simulates playback state so the full interactive OSD, wheel, seek bar, speed
//! stepping, ±10% skipping, auto-hide timer, and Settings panel remain testable.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_double, c_int, c_void};
use std::ptr;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use gtk4::GLArea;
use gtk4::prelude::*;

const MPV_RENDER_API_TYPE_OPENGL: &CStr = c"opengl";

const MPV_RENDER_PARAM_API_TYPE: c_int = 1;
const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
const MPV_RENDER_PARAM_OPENGL_FBO: c_int = 3;
const MPV_RENDER_PARAM_FLIP_Y: c_int = 4;
const MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 7;

const MPV_FORMAT_FLAG: c_int = 3;
const MPV_FORMAT_INT64: c_int = 4;
const MPV_FORMAT_DOUBLE: c_int = 5;

const GL_FRAMEBUFFER_BINDING: c_int = 0x8CA6;

#[repr(C)]
struct MpvRenderParam {
    r#type: c_int,
    data: *mut c_void,
}

type MpvGetProcAddressFn =
    Option<unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void>;

#[repr(C)]
struct MpvOpenglInitParams {
    get_proc_address: MpvGetProcAddressFn,
    get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
struct MpvOpenglFbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

type MpvCreateFn = unsafe extern "C" fn() -> *mut c_void;
type MpvInitializeFn = unsafe extern "C" fn(ctx: *mut c_void) -> c_int;
type MpvTerminateDestroyFn = unsafe extern "C" fn(ctx: *mut c_void);
type MpvSetOptionStringFn =
    unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char, data: *const c_char) -> c_int;
type MpvCommandFn = unsafe extern "C" fn(ctx: *mut c_void, args: *const *const c_char) -> c_int;
type MpvGetPropertyFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
) -> c_int;
type MpvSetPropertyStringFn =
    unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char, data: *const c_char) -> c_int;
type MpvSetPropertyFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
) -> c_int;
type MpvRenderContextCreateFn = unsafe extern "C" fn(
    res: *mut *mut c_void,
    mpv: *mut c_void,
    params: *mut MpvRenderParam,
) -> c_int;
type MpvRenderContextSetUpdateCallbackFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    callback: Option<unsafe extern "C" fn(*mut c_void)>,
    callback_ctx: *mut c_void,
);
type MpvRenderContextRenderFn =
    unsafe extern "C" fn(ctx: *mut c_void, params: *mut MpvRenderParam) -> c_int;
type MpvRenderContextFreeFn = unsafe extern "C" fn(ctx: *mut c_void);

type EglGetProcAddressFn = unsafe extern "C" fn(name: *const c_char) -> *mut c_void;
type GlGetIntegervFn = unsafe extern "C" fn(pname: c_int, data: *mut c_int);

struct GlLoader {
    egl_get_proc: Option<EglGetProcAddressFn>,
    glx_get_proc: Option<EglGetProcAddressFn>,
    gl_get_integerv: Option<GlGetIntegervFn>,
}

impl GlLoader {
    fn load() -> Self {
        unsafe {
            let egl_handle = libc::dlopen(c"libEGL.so.1".as_ptr(), libc::RTLD_LAZY | libc::RTLD_GLOBAL);
            let egl_get_proc = if !egl_handle.is_null() {
                let p = libc::dlsym(egl_handle, c"eglGetProcAddress".as_ptr());
                if p.is_null() {
                    None
                } else {
                    Some(std::mem::transmute::<*mut c_void, EglGetProcAddressFn>(p))
                }
            } else {
                None
            };

            let gl_handle = libc::dlopen(c"libGL.so.1".as_ptr(), libc::RTLD_LAZY | libc::RTLD_GLOBAL);
            let glx_get_proc = if !gl_handle.is_null() {
                let p = libc::dlsym(gl_handle, c"glXGetProcAddressARB".as_ptr());
                if p.is_null() {
                    None
                } else {
                    Some(std::mem::transmute::<*mut c_void, EglGetProcAddressFn>(p))
                }
            } else {
                None
            };

            let gl_get_integerv = Self::resolve_raw(egl_get_proc, glx_get_proc, c"glGetIntegerv".as_ptr())
                .map(|p| std::mem::transmute::<*mut c_void, GlGetIntegervFn>(p));

            Self {
                egl_get_proc,
                glx_get_proc,
                gl_get_integerv,
            }
        }
    }

    unsafe fn resolve_raw(
        egl: Option<EglGetProcAddressFn>,
        glx: Option<EglGetProcAddressFn>,
        name: *const c_char,
    ) -> Option<*mut c_void> {
        unsafe {
            if let Some(f) = egl {
                let p = f(name);
                if !p.is_null() {
                    return Some(p);
                }
            }
            if let Some(f) = glx {
                let p = f(name);
                if !p.is_null() {
                    return Some(p);
                }
            }
            let p = libc::dlsym(libc::RTLD_DEFAULT, name);
            if p.is_null() { None } else { Some(p) }
        }
    }

    fn current_fbo(&self) -> c_int {
        let mut fbo: c_int = 0;
        if let Some(get_int) = self.gl_get_integerv {
            unsafe { get_int(GL_FRAMEBUFFER_BINDING, &mut fbo) };
        }
        fbo
    }
}

unsafe extern "C" fn gl_get_proc_address(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    unsafe {
        if ctx.is_null() || name.is_null() {
            return ptr::null_mut();
        }
        let loader = &*(ctx as *const GlLoader);
        GlLoader::resolve_raw(loader.egl_get_proc, loader.glx_get_proc, name)
            .unwrap_or(ptr::null_mut())
    }
}

unsafe extern "C" fn mpv_update_callback(ctx: *mut c_void) {
    unsafe {
        if ctx.is_null() {
            return;
        }
        let flag = &*(ctx as *const AtomicBool);
        flag.store(true, Ordering::Release);
    }
}

struct MpvApi {
    _lib: *mut c_void,
    mpv_create: MpvCreateFn,
    mpv_initialize: MpvInitializeFn,
    mpv_terminate_destroy: MpvTerminateDestroyFn,
    mpv_set_option_string: MpvSetOptionStringFn,
    mpv_command: MpvCommandFn,
    mpv_get_property: MpvGetPropertyFn,
    mpv_set_property_string: MpvSetPropertyStringFn,
    mpv_set_property: MpvSetPropertyFn,
    mpv_render_context_create: MpvRenderContextCreateFn,
    mpv_render_context_set_update_callback: MpvRenderContextSetUpdateCallbackFn,
    mpv_render_context_render: MpvRenderContextRenderFn,
    mpv_render_context_free: MpvRenderContextFreeFn,
}

impl MpvApi {
    fn load() -> Option<Self> {
        unsafe {
            let lib = libc::dlopen(c"libmpv.so.2".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let p = libc::dlsym(lib, concat!($name, "\0").as_ptr() as *const c_char);
                    if p.is_null() {
                        libc::dlclose(lib);
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $ty>(p)
                }};
            }
            Some(Self {
                _lib: lib,
                mpv_create: sym!("mpv_create", MpvCreateFn),
                mpv_initialize: sym!("mpv_initialize", MpvInitializeFn),
                mpv_terminate_destroy: sym!("mpv_terminate_destroy", MpvTerminateDestroyFn),
                mpv_set_option_string: sym!("mpv_set_option_string", MpvSetOptionStringFn),
                mpv_command: sym!("mpv_command", MpvCommandFn),
                mpv_get_property: sym!("mpv_get_property", MpvGetPropertyFn),
                mpv_set_property_string: sym!("mpv_set_property_string", MpvSetPropertyStringFn),
                mpv_set_property: sym!("mpv_set_property", MpvSetPropertyFn),
                mpv_render_context_create: sym!(
                    "mpv_render_context_create",
                    MpvRenderContextCreateFn
                ),
                mpv_render_context_set_update_callback: sym!(
                    "mpv_render_context_set_update_callback",
                    MpvRenderContextSetUpdateCallbackFn
                ),
                mpv_render_context_render: sym!(
                    "mpv_render_context_render",
                    MpvRenderContextRenderFn
                ),
                mpv_render_context_free: sym!("mpv_render_context_free", MpvRenderContextFreeFn),
            })
        }
    }
}

struct LiveMpv {
    api: MpvApi,
    handle: *mut c_void,
    render_ctx: Option<*mut c_void>,
    loader: Box<GlLoader>,
    needs_render: Arc<AtomicBool>,
    callback_ctx: *const AtomicBool,
    pending_load: Option<String>,
}

impl LiveMpv {
    fn new(needs_render: Arc<AtomicBool>) -> Option<Self> {
        let api = MpvApi::load()?;
        unsafe {
            // Mandatory before mpv_create() when LANG=uk_UA.UTF-8 uses decimal comma.
            libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());

            let handle = (api.mpv_create)();
            if handle.is_null() {
                return None;
            }

            let set_opt = |k: &CStr, v: &CStr| {
                (api.mpv_set_option_string)(handle, k.as_ptr(), v.as_ptr());
            };
            set_opt(c"vo", c"libmpv");
            set_opt(c"ao", c"pipewire,pulse,alsa");
            set_opt(c"hwdec", c"auto-safe");
            set_opt(c"hwdec-codecs", c"all");
            set_opt(c"profile", c"fast");
            set_opt(c"vd-lavc-threads", c"0");
            set_opt(c"video-sync", c"audio");
            set_opt(c"cache", c"yes");
            set_opt(c"demuxer-max-bytes", c"64MiB");
            set_opt(c"demuxer-max-back-bytes", c"16MiB");
            set_opt(c"ytdl", c"yes");
            set_opt(c"keep-open", c"yes");
            set_opt(c"volume-max", c"150");
            set_opt(c"save-position-on-quit", c"yes");
            set_opt(c"terminal", c"no");
            set_opt(c"osc", c"no");
            set_opt(c"osd-level", c"0");

            if (api.mpv_initialize)(handle) < 0 {
                (api.mpv_terminate_destroy)(handle);
                return None;
            }

            Some(Self {
                api,
                handle,
                render_ctx: None,
                loader: Box::new(GlLoader::load()),
                callback_ctx: Arc::as_ptr(&needs_render),
                needs_render,
                pending_load: None,
            })
        }
    }

    fn init_gl(&mut self) -> bool {
        if self.render_ctx.is_some() {
            return true;
        }
        let loader_ptr = (&mut *self.loader) as *mut GlLoader as *mut c_void;
        let mut opengl_init = MpvOpenglInitParams {
            get_proc_address: Some(gl_get_proc_address),
            get_proc_address_ctx: loader_ptr,
        };
        let mut params = [
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_API_TYPE,
                data: MPV_RENDER_API_TYPE_OPENGL.as_ptr() as *mut c_void,
            },
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: (&mut opengl_init) as *mut MpvOpenglInitParams as *mut c_void,
            },
            MpvRenderParam {
                r#type: 0,
                data: ptr::null_mut(),
            },
        ];
        let mut ctx: *mut c_void = ptr::null_mut();
        let rc = unsafe {
            (self.api.mpv_render_context_create)(&mut ctx, self.handle, params.as_mut_ptr())
        };
        if rc < 0 || ctx.is_null() {
            return false;
        }
        unsafe {
            (self.api.mpv_render_context_set_update_callback)(
                ctx,
                Some(mpv_update_callback),
                self.callback_ctx as *mut c_void,
            );
        }
        self.render_ctx = Some(ctx);

        if let Some(target) = self.pending_load.take() {
            self.command(&["loadfile", &target, "replace"]);
            self.set_flag("pause", false);
        }
        true
    }

    fn free_gl(&mut self) {
        if let Some(ctx) = self.render_ctx.take() {
            unsafe {
                (self.api.mpv_render_context_set_update_callback)(ctx, None, ptr::null_mut());
                (self.api.mpv_render_context_free)(ctx);
            }
        }
    }

    fn render(&self, w: c_int, h: c_int) {
        let Some(ctx) = self.render_ctx else {
            return;
        };
        let mut fbo = MpvOpenglFbo {
            fbo: self.loader.current_fbo(),
            w: w.max(1),
            h: h.max(1),
            internal_format: 0,
        };
        let mut flip_y: c_int = 1;
        let mut block: c_int = 0;
        let mut params = [
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_OPENGL_FBO,
                data: (&mut fbo) as *mut MpvOpenglFbo as *mut c_void,
            },
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_FLIP_Y,
                data: (&mut flip_y) as *mut c_int as *mut c_void,
            },
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: (&mut block) as *mut c_int as *mut c_void,
            },
            MpvRenderParam {
                r#type: 0,
                data: ptr::null_mut(),
            },
        ];
        unsafe {
            (self.api.mpv_render_context_render)(ctx, params.as_mut_ptr());
        }
    }

    fn command(&self, args: &[&str]) {
        let cstrings: Vec<CString> = args.iter().filter_map(|s| CString::new(*s).ok()).collect();
        let mut ptrs: Vec<*const c_char> = cstrings.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(ptr::null());
        unsafe {
            (self.api.mpv_command)(self.handle, ptrs.as_ptr());
        }
    }

    fn set_prop_str(&self, name: &str, val: &str) {
        if let (Ok(n), Ok(v)) = (CString::new(name), CString::new(val)) {
            unsafe {
                (self.api.mpv_set_property_string)(self.handle, n.as_ptr(), v.as_ptr());
            }
        }
    }

    fn set_flag(&self, name: &str, val: bool) {
        if let Ok(n) = CString::new(name) {
            let mut flag: c_int = if val { 1 } else { 0 };
            unsafe {
                (self.api.mpv_set_property)(
                    self.handle,
                    n.as_ptr(),
                    MPV_FORMAT_FLAG,
                    (&mut flag) as *mut c_int as *mut c_void,
                );
            }
        }
    }

    fn get_flag(&self, name: &str) -> Option<bool> {
        let n = CString::new(name).ok()?;
        let mut flag: c_int = 0;
        let rc = unsafe {
            (self.api.mpv_get_property)(
                self.handle,
                n.as_ptr(),
                MPV_FORMAT_FLAG,
                (&mut flag) as *mut c_int as *mut c_void,
            )
        };
        if rc >= 0 { Some(flag != 0) } else { None }
    }

    fn get_double(&self, name: &str) -> Option<f64> {
        let n = CString::new(name).ok()?;
        let mut val: c_double = 0.0;
        let rc = unsafe {
            (self.api.mpv_get_property)(
                self.handle,
                n.as_ptr(),
                MPV_FORMAT_DOUBLE,
                (&mut val) as *mut c_double as *mut c_void,
            )
        };
        if rc >= 0 && val.is_finite() {
            Some(val)
        } else {
            None
        }
    }

    fn get_i64(&self, name: &str) -> Option<i64> {
        let n = CString::new(name).ok()?;
        let mut val: i64 = 0;
        let rc = unsafe {
            (self.api.mpv_get_property)(
                self.handle,
                n.as_ptr(),
                MPV_FORMAT_INT64,
                (&mut val) as *mut i64 as *mut c_void,
            )
        };
        if rc >= 0 { Some(val) } else { None }
    }

    fn load(&mut self, target: &str) {
        if self.render_ctx.is_some() {
            self.command(&["loadfile", target, "replace"]);
            self.set_flag("pause", false);
        } else {
            self.pending_load = Some(target.to_string());
        }
        self.needs_render.store(true, Ordering::Release);
    }

    fn stop(&mut self) {
        self.pending_load = None;
        self.command(&["stop"]);
    }
}

impl Drop for LiveMpv {
    fn drop(&mut self) {
        self.free_gl();
        unsafe {
            (self.api.mpv_terminate_destroy)(self.handle);
        }
    }
}

struct SimState {
    active: bool,
    paused: bool,
    position: f64,
    duration: f64,
    speed: f64,
    aid: i64,
    sid: i64,
    last_tick: Instant,
}

impl Default for SimState {
    fn default() -> Self {
        Self {
            active: false,
            paused: false,
            position: 0.0,
            duration: 5400.0,
            speed: 1.0,
            aid: 1,
            sid: 0,
            last_tick: Instant::now(),
        }
    }
}

impl SimState {
    fn advance(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64().clamp(0.0, 1.0);
        self.last_tick = now;
        if self.active && !self.paused {
            self.position = (self.position + dt * self.speed).clamp(0.0, self.duration);
            if self.position >= self.duration {
                self.paused = true;
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlaybackSnapshot {
    pub paused: bool,
    pub position: f64,
    pub duration: f64,
    pub speed: f64,
    pub aid: i64,
    pub sid: i64,
}

struct Inner {
    live: Option<LiveMpv>,
    sim: SimState,
}

#[derive(Clone)]
pub struct VideoBackend {
    inner: Rc<RefCell<Inner>>,
    is_live: bool,
}

impl VideoBackend {
    pub fn new() -> (Self, GLArea) {
        let needs_render = Arc::new(AtomicBool::new(false));
        let live = LiveMpv::new(needs_render.clone());
        let is_live = live.is_some();

        let inner = Rc::new(RefCell::new(Inner {
            live,
            sim: SimState::default(),
        }));

        let gl_area = GLArea::new();
        gl_area.set_hexpand(true);
        gl_area.set_vexpand(true);
        gl_area.set_auto_render(false);
        gl_area.set_has_depth_buffer(false);
        gl_area.set_has_stencil_buffer(false);
        gl_area.set_can_target(false);
        gl_area.set_visible(is_live);

        if is_live {
            let inner_realize = inner.clone();
            gl_area.connect_realize(move |area| {
                area.make_current();
                if area.error().is_some() {
                    return;
                }
                if let Some(mpv) = inner_realize.borrow_mut().live.as_mut() {
                    mpv.init_gl();
                }
            });

            let inner_unrealize = inner.clone();
            gl_area.connect_unrealize(move |area| {
                area.make_current();
                if let Some(mpv) = inner_unrealize.borrow_mut().live.as_mut() {
                    mpv.free_gl();
                }
            });

            let inner_render = inner.clone();
            gl_area.connect_render(move |area, _ctx| {
                let scale = area.scale_factor().max(1);
                let w = area.width().max(1) * scale;
                let h = area.height().max(1) * scale;
                if let Some(mpv) = inner_render.borrow().live.as_ref() {
                    mpv.render(w, h);
                }
                gtk4::glib::Propagation::Stop
            });

            gl_area.add_tick_callback(move |area, _clock| {
                if needs_render.swap(false, Ordering::AcqRel) {
                    area.queue_render();
                }
                gtk4::glib::ControlFlow::Continue
            });
        }

        (Self { inner, is_live }, gl_area)
    }

    pub fn is_live(&self) -> bool {
        self.is_live
    }

    pub fn load(&self, target: &str) {
        let mut inner = self.inner.borrow_mut();
        inner.sim.active = true;
        inner.sim.paused = false;
        inner.sim.position = 0.0;
        inner.sim.last_tick = Instant::now();
        if let Some(mpv) = inner.live.as_mut() {
            mpv.load(target);
        }
    }

    pub fn stop(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.sim.active = false;
        inner.sim.paused = true;
        inner.sim.position = 0.0;
        if let Some(mpv) = inner.live.as_mut() {
            mpv.stop();
        }
    }

    pub fn toggle_pause(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        inner.sim.advance();
        if let Some(mpv) = inner.live.as_ref() {
            let cur = mpv.get_flag("pause").unwrap_or(inner.sim.paused);
            let target = !cur;
            mpv.set_flag("pause", target);
            inner.sim.paused = target;
            target
        } else {
            inner.sim.paused = !inner.sim.paused;
            inner.sim.paused
        }
    }

    pub fn seek_abs(&self, secs: f64) {
        let mut inner = self.inner.borrow_mut();
        inner.sim.advance();
        let clamped = secs.max(0.0);
        inner.sim.position = clamped.min(inner.sim.duration.max(1.0));
        if let Some(mpv) = inner.live.as_ref() {
            let s = format!("{clamped:.3}");
            mpv.command(&["seek", &s, "absolute"]);
        }
    }

    pub fn seek_percent_rel(&self, delta_pct: f64) {
        let mut inner = self.inner.borrow_mut();
        inner.sim.advance();
        let dur = inner
            .live
            .as_ref()
            .and_then(|m| m.get_double("duration"))
            .unwrap_or(inner.sim.duration)
            .max(1.0);
        let cur = inner
            .live
            .as_ref()
            .and_then(|m| m.get_double("time-pos"))
            .unwrap_or(inner.sim.position);
        let target = (cur + dur * (delta_pct / 100.0)).clamp(0.0, dur);
        inner.sim.duration = dur;
        inner.sim.position = target;
        if let Some(mpv) = inner.live.as_ref() {
            let s = format!("{target:.3}");
            mpv.command(&["seek", &s, "absolute"]);
        }
    }

    pub fn set_speed(&self, speed: f64) {
        let mut inner = self.inner.borrow_mut();
        inner.sim.advance();
        inner.sim.speed = speed.clamp(0.25, 3.0);
        if let Some(mpv) = inner.live.as_ref() {
            let s = format!("{:.2}", inner.sim.speed);
            mpv.set_prop_str("speed", &s);
        }
    }

    pub fn cycle_audio(&self) {
        let mut inner = self.inner.borrow_mut();
        if let Some(mpv) = inner.live.as_ref() {
            mpv.command(&["cycle", "aid"]);
            if let Some(aid) = mpv.get_i64("aid") {
                inner.sim.aid = aid;
            }
        } else {
            inner.sim.aid = if inner.sim.aid >= 3 { 1 } else { inner.sim.aid + 1 };
        }
    }

    pub fn cycle_sub(&self) {
        let mut inner = self.inner.borrow_mut();
        if let Some(mpv) = inner.live.as_ref() {
            mpv.command(&["cycle", "sid"]);
            inner.sim.sid = mpv.get_i64("sid").unwrap_or(0);
        } else {
            inner.sim.sid = if inner.sim.sid >= 2 { 0 } else { inner.sim.sid + 1 };
        }
    }

    pub fn set_hwdec(&self, mode: &str) {
        let inner = self.inner.borrow();
        if let Some(mpv) = inner.live.as_ref() {
            mpv.set_prop_str("hwdec", mode);
        }
    }

    pub fn set_aspect(&self, aspect: &str) {
        let inner = self.inner.borrow();
        if let Some(mpv) = inner.live.as_ref() {
            let val = if aspect == "auto" { "-1" } else { aspect };
            mpv.set_prop_str("video-aspect-override", val);
        }
    }

    pub fn poll_state(&self) -> PlaybackSnapshot {
        let mut guard = self.inner.borrow_mut();
        let inner = &mut *guard;
        inner.sim.advance();
        if let Some(mpv) = inner.live.as_ref() {
            if let Some(p) = mpv.get_flag("pause") {
                inner.sim.paused = p;
            }
            if let Some(pos) = mpv.get_double("time-pos") {
                inner.sim.position = pos;
            }
            if let Some(dur) = mpv.get_double("duration")
                && dur > 0.0
            {
                inner.sim.duration = dur;
            }
            if let Some(spd) = mpv.get_double("speed") {
                inner.sim.speed = spd;
            }
            if let Some(aid) = mpv.get_i64("aid") {
                inner.sim.aid = aid;
            }
            if let Some(sid) = mpv.get_i64("sid") {
                inner.sim.sid = sid;
            }
        }
        PlaybackSnapshot {
            paused: inner.sim.paused,
            position: inner.sim.position,
            duration: inner.sim.duration.max(1.0),
            speed: inner.sim.speed,
            aid: inner.sim.aid,
            sid: inner.sim.sid,
        }
    }
}
