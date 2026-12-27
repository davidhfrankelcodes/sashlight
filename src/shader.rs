//! Custom pixel shaders over a pane, as in Windows Terminal: `experimental.pixelShaderPath`.
//!
//! While a pane is drawn, everything goes to a texture. The shader then draws that on the window.
//! Shaders are in HLSL, or in the GLSL that Shadertoy and Ghostty use (those have a `mainImage`).

use crate::hlsl;
use eframe::egui::{self, Color32, PaintCallbackInfo, Rect};
use eframe::egui_glow::CallbackFn;
use eframe::glow::{self, HasContext, PixelUnpackData};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Instant;

/// For shaders from Shadertoy. There, `fragCoord` starts at the bottom, but Ghostty's start at the top.
const TOY_TOP: &str = "#version 330 core
uniform vec4 zz_cb[2];
uniform sampler2D zz_tex0;
uniform sampler2D zz_tex1;
uniform vec4 zz_rect;
out vec4 zz_out;
#define iChannel0 zz_tex0
#define iChannel1 zz_tex1
#define iResolution vec3(zz_rect.zw, 1.0)
#define iTime zz_cb[0].x
#define iTimeDelta (1.0 / 60.0)
#define iFrame int(zz_cb[0].x * 60.0)
#define iMouse vec4(0.0)
#define iDate vec4(0.0)
#line 1
";
const TOY_END: &str = "
void main() {
    vec4 c = vec4(0.0);
    mainImage(c, vec2(gl_FragCoord.x - zz_rect.x, zz_rect.y - gl_FragCoord.y));
    zz_out = c;
}
";
const VERTEX: &str = "#version 330 core
void main() { gl_Position = vec4(vec2(gl_VertexID & 1, gl_VertexID >> 1) * 4.0 - 1.0, 0.0, 1.0); }
";

/// The largest image to give to a shader, in pixels each way.
const MAX_IMAGE: u32 = 4096;

pub struct Shader {
    path: String,
    glsl: String,
    image: Option<image::RgbaImage>,
    /// It uses the time, so it has to be drawn all the time.
    pub animated: bool,
    /// Why it can't be used.
    error: Mutex<Option<String>>,
    broken: AtomicBool,
}

/// Some shader is gone, but what it had in graphics memory isn't.
static LEFTOVERS: AtomicBool = AtomicBool::new(false);

impl Drop for Shader {
    fn drop(&mut self) {
        LEFTOVERS.store(true, Relaxed);
    }
}

fn translate(path: &Path) -> Result<(String, bool), String> {
    let read = |p: &Path| std::fs::read(p).map(|b| String::from_utf8_lossy(&b).into_owned());
    let text = read(path).map_err(|e| e.to_string())?;
    if text.contains("mainImage") {
        return Ok((format!("{TOY_TOP}{text}{TOY_END}"), text.contains("iTime") || text.contains("iFrame")));
    }
    let include = |n: &str| {
        let n: PathBuf = n.replace('\\', "/").into();
        read(&path.parent().unwrap_or(Path::new("")).join(n)).ok()
    };
    hlsl::translate(&text, &include).map(|t| (t.glsl, t.animated))
}

impl Shader {
    pub fn load(path: &str, image: &str) -> Arc<Self> {
        let mut error = None;
        let (glsl, animated) = translate(Path::new(&crate::settings::expand(path))).unwrap_or_else(|e| {
            error = Some(e);
            Default::default()
        });
        let image = (!image.is_empty()).then(|| {
            let bytes = std::fs::read(crate::settings::expand(image)).map_err(|e| e.to_string())?;
            let i = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
            let large = i.width().max(i.height()) > MAX_IMAGE;
            Ok::<_, String>(if large { i.thumbnail(MAX_IMAGE, MAX_IMAGE) } else { i }.to_rgba8())
        });
        let image = image.transpose().unwrap_or_else(|e| {
            error.get_or_insert(format!("the image can't be used: {e}"));
            None
        });
        let broken = AtomicBool::new(error.is_some());
        Arc::new(Shader { path: path.into(), glsl, image, animated, error: Mutex::new(error), broken })
    }

    pub fn works(&self) -> bool {
        !self.broken.load(Relaxed)
    }

    /// What is wrong with it, once.
    pub fn take_error(&self) -> Option<String> {
        Some(format!("The shader {} can't be used: {}", self.path, self.error.lock().unwrap().take()?))
    }

    fn fail(&self, e: String) {
        *self.error.lock().unwrap() = Some(e);
        self.broken.store(true, Relaxed);
    }

    /// From here to `end`, everything `p` draws goes to the shader.
    pub fn begin(self: &Arc<Self>, p: &egui::Painter, rect: Rect) {
        let (me, ctx) = (self.clone(), p.ctx().clone());
        callback(p, rect, move |gpu, info| {
            gpu.begin(&me, &info).unwrap_or_else(|e| {
                me.fail(e);
                ctx.request_repaint();
            })
        });
    }

    pub fn end(self: &Arc<Self>, p: &egui::Painter, rect: Rect, background: Color32) {
        let me = self.clone();
        callback(p, rect, move |gpu, info| gpu.end(&me, &info, background));
    }
}

/// Give back what shaders that are gone had in graphics memory.
pub fn tidy(p: &egui::Painter) {
    if LEFTOVERS.swap(false, Relaxed) {
        callback(p, p.clip_rect(), |gpu, _| gpu.tidy());
    }
}

fn callback(p: &egui::Painter, rect: Rect, f: impl Fn(&mut Gpu, PaintCallbackInfo) + Send + Sync + 'static) {
    let f = CallbackFn::new(move |info, painter| {
        // The window may be gone, and its context with it
        GPUS.with_borrow_mut(|all| {
            all.retain(|g| Arc::strong_count(&g.gl) > 1);
            let i = all.iter().position(|g| Arc::ptr_eq(&g.gl, painter.gl())).unwrap_or_else(|| {
                all.push(Gpu { gl: painter.gl().clone(), vao: None, screen: None, loaded: vec![], copying: false });
                all.len() - 1
            });
            f(&mut all[i], info);
        });
    });
    p.add(egui::PaintCallback { rect, callback: Arc::new(f) });
}

thread_local! {
    /// One for each OpenGL context: one a window on macOS, and otherwise just one.
    static GPUS: RefCell<Vec<Gpu>> = const { RefCell::new(vec![]) };
}

struct Target {
    frame: glow::Framebuffer,
    texture: glow::Texture,
    size: (i32, i32),
}

struct Loaded {
    shader: Weak<Shader>,
    program: glow::Program,
    image: glow::Texture,
    /// The text, with nothing around it.
    pane: Option<Target>,
}

struct Gpu {
    gl: Arc<glow::Context>,
    vao: Option<glow::VertexArray>,
    /// As large as the window, because that's what egui draws on.
    screen: Option<Target>,
    loaded: Vec<Loaded>,
    /// Between a `begin` that worked and its `end`.
    copying: bool,
}

const RGBA: u32 = glow::RGBA;
const T2D: u32 = glow::TEXTURE_2D;

// Safe throughout: these are called while egui paints, so the context they belong to is the current one.
impl Gpu {
    fn texture(&self, size: (i32, i32), pixels: Option<&[u8]>) -> Result<glow::Texture, String> {
        let gl = &self.gl;
        unsafe {
            let t = gl.create_texture()?;
            gl.bind_texture(T2D, Some(t));
            for (k, v) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                // Nothing beyond the edges, as in Windows Terminal
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_BORDER),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_BORDER),
            ] {
                gl.tex_parameter_i32(T2D, k, v as i32);
            }
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_image_2d(T2D, 0, glow::RGBA8 as i32, size.0, size.1, 0, RGBA, glow::UNSIGNED_BYTE, PixelUnpackData::Slice(pixels));
            gl.bind_texture(T2D, None);
            Ok(t)
        }
    }

    fn target(&self, old: Option<Target>, size: (i32, i32)) -> Result<Target, String> {
        if let Some(t) = old {
            if t.size == size {
                return Ok(t);
            }
            self.free(t);
        }
        let texture = self.texture(size, None)?;
        unsafe {
            let frame = self.gl.create_framebuffer()?;
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(frame));
            self.gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, T2D, Some(texture), 0);
            let ok = self.gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            let t = Target { frame, texture, size };
            if ok {
                return Ok(t);
            }
            self.free(t);
            Err("this graphics driver can't draw to a texture".into())
        }
    }

    fn free(&self, t: Target) {
        unsafe {
            self.gl.delete_framebuffer(t.frame);
            self.gl.delete_texture(t.texture);
        }
    }

    fn tidy(&mut self) {
        let (gone, kept) = std::mem::take(&mut self.loaded).into_iter().partition(|l: &Loaded| l.shader.strong_count() == 0);
        self.loaded = kept;
        for l in gone {
            unsafe {
                self.gl.delete_program(l.program);
                self.gl.delete_texture(l.image);
            }
            l.pane.into_iter().for_each(|t| self.free(t));
        }
        if self.loaded.is_empty() {
            self.screen.take().into_iter().for_each(|t| self.free(t));
        }
    }

    fn compile(&self, fragment: &str) -> Result<glow::Program, String> {
        let gl = &self.gl;
        let v = gl.version();
        if v.is_embedded || (v.major, v.minor) < (3, 3) {
            return Err(format!("OpenGL 3.3 is needed, and this is {}{}.{}", if v.is_embedded { "ES " } else { "" }, v.major, v.minor));
        }
        unsafe {
            let program = gl.create_program()?;
            let mut result = Ok(());
            for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, fragment)] {
                let s = gl.create_shader(kind)?;
                gl.shader_source(s, source);
                gl.compile_shader(s);
                if !gl.get_shader_compile_status(s) {
                    result = Err(gl.get_shader_info_log(s));
                }
                gl.attach_shader(program, s);
                // It goes when the program does
                gl.delete_shader(s);
            }
            if result.is_ok() {
                gl.link_program(program);
                if !gl.get_program_link_status(program) {
                    result = Err(gl.get_program_info_log(program));
                }
            }
            if let Err(e) = result {
                gl.delete_program(program);
                return Err(e.trim().chars().take(600).collect());
            }
            Ok(program)
        }
    }

    fn position(&self, s: &Arc<Shader>) -> Option<usize> {
        self.loaded.iter().position(|l| std::ptr::eq(l.shader.as_ptr(), Arc::as_ptr(s)))
    }

    fn begin(&mut self, s: &Arc<Shader>, info: &PaintCallbackInfo) -> Result<(), String> {
        self.copying = false;
        if !s.works() {
            return Ok(());
        }
        if self.position(s).is_none() {
            let program = self.compile(&s.glsl)?;
            let image = match &s.image {
                Some(i) => self.texture((i.width() as i32, i.height() as i32), Some(i.as_raw())),
                None => self.texture((1, 1), Some(&[0; 4])),
            };
            self.loaded.push(Loaded { shader: Arc::downgrade(s), program, image: image?, pane: None });
        }
        if self.vao.is_none() {
            self.vao = Some(unsafe { self.gl.create_vertex_array()? });
        }
        let [w, h] = info.screen_size_px;
        let old = self.screen.take();
        let screen = self.target(old, (w as i32, h as i32))?;
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(screen.frame));
            // egui limits this to the pane
            self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
        }
        self.screen = Some(screen);
        self.copying = true;
        Ok(())
    }

    fn end(&mut self, s: &Arc<Shader>, info: &PaintCallbackInfo, background: Color32) {
        if !std::mem::take(&mut self.copying) {
            return;
        }
        let r = info.viewport_in_pixels();
        let (x, y, w, h) = (r.left_px, r.from_bottom_px, r.width_px.max(1), r.height_px.max(1));
        let i = self.position(s).expect("begin has just used it");
        let old = self.loaded[i].pane.take();
        let pane = self.target(old, (w, h));
        let (gl, screen) = (&self.gl, self.screen.as_ref().expect("begin has just used it"));
        let pane = match pane {
            Ok(p) => p,
            Err(e) => {
                unsafe { gl.bind_framebuffer(glow::FRAMEBUFFER, None) };
                return s.fail(e);
            }
        };
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        // Starts over every 1000 seconds, before it gets too large to be precise. The same as in Windows Terminal
        let time = (START.elapsed().as_secs_f64() % 1000.0) as f32;
        let bg = background.to_array().map(|c| c as f32 / 255.0);
        unsafe {
            // The first row is the top one from here on, as in Direct3D
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(screen.frame));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(pane.frame));
            gl.blit_framebuffer(x, y, x + w, y + h, 0, h, w, 0, glow::COLOR_BUFFER_BIT, glow::NEAREST);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.enable(glow::SCISSOR_TEST);

            let l = &self.loaded[i];
            gl.use_program(Some(l.program));
            let set = |n: &str| gl.get_uniform_location(l.program, n);
            let values = [time, info.pixels_per_point, w as f32, h as f32, bg[0], bg[1], bg[2], bg[3]];
            gl.uniform_4_f32_slice(set("zz_cb").as_ref(), &values);
            gl.uniform_4_f32(set("zz_rect").as_ref(), x as f32, (y + h) as f32, w as f32, h as f32);
            for (n, t, unit) in [("zz_tex1", l.image, 1), ("zz_tex0", pane.texture, 0)] {
                gl.uniform_1_i32(set(n).as_ref(), unit);
                gl.active_texture(glow::TEXTURE0 + unit as u32);
                gl.bind_texture(T2D, Some(t));
            }
            gl.bind_vertex_array(self.vao);
            // Over the background, with the way of blending that egui has set
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.bind_vertex_array(None);
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(T2D, None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(T2D, None);
        }
        self.loaded[i].pane = Some(pane);
    }
}
