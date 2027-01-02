//! Stand-ins for what the desktops on Linux need, with the same names as there.

use crate::cli::{self, Cli};
use crate::input::{Bridge, Wrapper};
use crate::settings::{OptionAsAlt, Settings};
use crate::summon::{Desktop, Monitor, Summon};
use crate::transfer::Package;
use crate::{Action, Adopted, app::App, ipc};
use eframe::egui;
use eframe::{EframeWinitApplication, UserEvent};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::sel;
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSPoint, NSRect, NSUserDefaults, ns_string};
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::WindowId;

const IN_APP: &str = ".app/Contents/MacOS/";

/// Started through a link in `PATH`, macOS doesn't see that we belong to an app. Start again from there.
pub fn enter_app() {
    use std::os::unix::process::CommandExt;
    if let Ok(exe) = std::env::current_exe()
        && exe.is_symlink()
        && let Ok(real) = exe.canonicalize()
        && real.to_string_lossy().contains(IN_APP)
    {
        // This only returns if it fails, and then we can still go on from here
        let _ = std::process::Command::new(real).args(std::env::args_os().skip(1)).exec();
    }
}

/// Holding a key repeats it, rather than offering accents. Someone's own choice for this still wins.
pub fn repeat_keys() {
    let no = NSNumber::new_bool(false);
    let no: &AnyObject = no.as_ref();
    let d = NSDictionary::from_slices(&[ns_string!("ApplePressAndHoldEnabled")], &[no]);
    // Safe: that setting is a boolean
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&d) };
}

/// What to show in the Dock. An app has its own icon, which an empty one here leaves alone.
pub fn icon() -> egui::IconData {
    let bundled = std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(IN_APP));
    if bundled { Default::default() } else { crate::icon_data(include_bytes!("../macos/icon.svg"), 512).unwrap_or_default() }
}

/// A window to open in this process.
#[derive(Default)]
pub struct Request {
    pub cli: Cli,
    pub name: String,
    pub tab: Option<Package>,
    pub restore: Option<String>,
    pub near: Option<egui::Pos2>,
    /// Someone at a prompt asked for it, so another app may be in front.
    pub from_outside: bool,
}

thread_local!(static REQUESTS: RefCell<Vec<Request>> = const { RefCell::new(vec![]) });

/// Open a window soon. Only works from the thread that windows are on.
pub fn open(r: Request) {
    REQUESTS.with_borrow_mut(|q| q.push(r));
}

enum Ask {
    Summon(Summon),
    /// The window with this key.
    PutAway(u32),
    /// Someone clicked the icon in the Dock.
    Reopen,
    /// Show the windows that were hidden in the menu bar.
    AllBack,
}
thread_local!(static ASKS: RefCell<Vec<Ask>> = const { RefCell::new(vec![]) });

/// Bring a window to the front soon, or put it away. Also only from that thread.
pub fn summon(s: Summon) {
    ask(Ask::Summon(s));
}

/// Hide the quake window, which `key` belongs to.
pub fn put_away(key: u32) {
    ask(Ask::PutAway(key));
}

fn ask(a: Ask) {
    ASKS.with_borrow_mut(|q| q.push(a));
}

fn ns_app() -> Retained<AnyObject> {
    // Safe: that is what the method returns
    unsafe { objc2::msg_send![objc2::class!(NSApplication), sharedApplication] }
}

/// Where a window goes when it moves between screens: as far from the top left corner, if it fits.
/// Up is where numbers are larger.
fn carried(w: NSRect, from: NSRect, to: NSRect) -> NSPoint {
    let right = to.origin.x + to.size.width - w.size.width;
    let x = (w.origin.x - from.origin.x + to.origin.x).min(right).max(to.origin.x);
    let down = from.origin.y + from.size.height - w.origin.y - w.size.height;
    let highest = to.origin.y + to.size.height - w.size.height;
    NSPoint::new(x, (highest - down).max(to.origin.y).min(highest))
}

fn has(r: NSRect, p: NSPoint) -> bool {
    p.x >= r.origin.x && p.x < r.origin.x + r.size.width && p.y >= r.origin.y && p.y < r.origin.y + r.size.height
}

fn screens() -> Retained<NSArray<AnyObject>> {
    // Safe: that is what the method returns
    unsafe { objc2::msg_send![objc2::class!(NSScreen), screens] }
}

/// The screen with the middle of a window.
fn screen_of(w: NSRect) -> Option<Retained<AnyObject>> {
    let middle = NSPoint::new(w.origin.x + w.size.width / 2.0, w.origin.y + w.size.height / 2.0);
    // Safe: that is what the method returns
    screens().iter().find(|s| has(unsafe { objc2::msg_send![&**s, frame] }, middle))
}

/// Where the pointer is, in points from the top left of the first screen.
#[cfg_attr(test, allow(dead_code))]
pub fn pointer() -> Option<(f32, f32)> {
    // Safe: these are the types of those methods
    unsafe {
        let p: NSPoint = objc2::msg_send![objc2::class!(NSEvent), mouseLocation];
        let first: NSRect = objc2::msg_send![&*screens().iter().next()?, frame];
        Some((p.x as f32, (first.size.height - p.y) as f32))
    }
}

/// Put a window on the screen that is asked for.
fn change_screen(w: &AnyObject, m: Monitor) {
    use objc2::{class, msg_send};
    // Safe: these are the types of those methods, and this is the main thread
    unsafe {
        let to: Option<Retained<AnyObject>> = match m {
            Monitor::Any => None,
            // The one with the window that has the keyboard
            Monitor::ToCurrent => msg_send![class!(NSScreen), mainScreen],
            Monitor::ToMouse => {
                let p: NSPoint = msg_send![class!(NSEvent), mouseLocation];
                screens().iter().find(|s| has(msg_send![&**s, frame], p))
            }
        };
        let frame: NSRect = msg_send![w, frame];
        let from = screen_of(frame);
        let Some(to) = to.filter(|t| from.as_ref().is_none_or(|f| !std::ptr::eq(&**f, &**t))) else { return };
        let room: NSRect = msg_send![&*to, visibleFrame];
        let old: NSRect = from.map_or(room, |f| msg_send![&*f, visibleFrame]);
        let _: () = msg_send![w, setFrameOrigin: carried(frame, old, room)];
    }
}

/// Tell a window to do something, on behalf of nobody in particular.
fn tell(w: &AnyObject, what: objc2::runtime::Sel) {
    use objc2::runtime::MessageReceiver;
    // Safe: this is the main thread, and only called with methods that take a sender and return nothing
    unsafe { w.send_message(what, (std::ptr::null::<AnyObject>(),)) }
}

fn is(w: &AnyObject, what: objc2::runtime::Sel) -> bool {
    use objc2::runtime::{Bool, MessageReceiver};
    // Safe: only called with methods that take nothing and return a boolean
    let yes: Bool = unsafe { w.send_message(what, ()) };
    yes.as_bool()
}

thread_local! {
    /// The app that was in front before one of our windows was summoned.
    static BEFORE: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
}

fn app_in_front() -> Option<Retained<AnyObject>> {
    use objc2::{class, msg_send};
    // Safe: these are the types of those methods
    unsafe {
        let space: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
        let app: Option<Retained<AnyObject>> = msg_send![&*space, frontmostApplication];
        app.filter(|a| {
            let pid: i32 = msg_send![&**a, processIdentifier];
            pid != std::process::id() as i32
        })
    }
}

/// Take a window off the screen, and give the keyboard back to who had it. `others` tells whether
/// more of our windows can be seen.
fn go(w: &AnyObject, is_quake: bool, others: bool) {
    let app = ns_app();
    let had_keyboard = is(&app, sel!(isActive)) && is(w, sel!(isKeyWindow));
    if had_keyboard && !others {
        // It comes back with a click on the icon in the Dock
        return tell(&app, sel!(hide:));
    }
    tell(w, if is_quake { sel!(orderOut:) } else { sel!(miniaturize:) });
    if had_keyboard && let Some(b) = BEFORE.take() {
        // Safe: these are the types of those methods. The first is new in macOS 14
        unsafe {
            if objc2::msg_send![&*app, respondsToSelector: sel!(yieldActivationToApplication:)] {
                let _: () = objc2::msg_send![&*app, yieldActivationToApplication: &*b];
            }
            let _: bool = objc2::msg_send![&*b, activateWithOptions: 0usize];
        }
    }
}

thread_local! {
    /// The address of the quake window.
    static QUAKE: Cell<*const AnyObject> = const { Cell::new(std::ptr::null()) };
}

/// macOS keeps the title bars of windows below the menu bar, even if they are only to slide in from there.
/// We place the quake window ourselves, so let that go anywhere.
fn unbind(w: &AnyObject) {
    use objc2::runtime::{Imp, Sel};
    type Limit = extern "C-unwind" fn(&AnyObject, Sel, NSRect, *mut AnyObject) -> NSRect;
    extern "C-unwind" fn limit(w: &AnyObject, _: Sel, frame: NSRect, screen: *mut AnyObject) -> NSRect {
        if std::ptr::eq(w, QUAKE.get()) {
            return frame;
        }
        // Safe: what would have happened without this method, which is only there for windows
        unsafe { objc2::msg_send![super(w, objc2::class!(NSWindow)), constrainFrameRect: frame, toScreen: screen] }
    }
    QUAKE.set(w);
    // It slides, so macOS shouldn't also make it grow
    const NO_ANIMATION: isize = 2;
    // Safe: that is the type of the method
    let () = unsafe { objc2::msg_send![w, setAnimationBehavior: NO_ANIMATION] };
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // Safe: `Limit` is the type of that method
        unsafe { override_window(w, sel!(constrainFrameRect:toScreen:), std::mem::transmute::<Limit, Imp>(limit)) }
    });
}

/// Give winit's class for windows a method that `NSWindow` has, which it doesn't override itself.
///
/// # Safety
/// `f` has to have the type of that method.
unsafe fn override_window(w: &AnyObject, method: objc2::runtime::Sel, f: objc2::runtime::Imp) {
    if let Some(m) = objc2::class!(NSWindow).instance_method(method) {
        let class: *const objc2::runtime::AnyClass = w.class();
        // Safe: it has the types of the method it stands in for
        unsafe { objc2::ffi::class_addMethod(class.cast_mut(), method, f, objc2::ffi::method_getTypeEncoding(m)) };
    }
}

const FULL_SCREEN: usize = 1 << 14;

fn is_full_screen(w: &AnyObject) -> bool {
    // Safe: that is what the method returns
    let style: usize = unsafe { objc2::msg_send![w, styleMask] };
    style & FULL_SCREEN != 0
}

/// Whether a window is neither on a desktop nor in the Dock.
fn is_away(w: &AnyObject) -> bool {
    !is(w, sel!(isVisible)) && !is(w, sel!(isMiniaturized))
}

/// Bring a window to the front. The quake window goes to the top of the screen.
fn come(w: &AnyObject, s: &Summon, is_quake: bool) {
    use objc2::{class, msg_send};
    const MOVES_TO_ACTIVE_SPACE: usize = 1 << 1;
    let app = ns_app();
    // Safe: these are the types of those methods, and this is the main thread
    unsafe {
        if !is(&app, sel!(isActive)) || app_in_front().is_some() {
            BEFORE.set(app_in_front());
        } else if !is(w, sel!(isKeyWindow)) {
            BEFORE.set(None);
        }
        let hidden = is(&app, sel!(isHidden)) || !is(w, sel!(isVisible));
        let movable = !is_full_screen(w);
        let fetch = s.desktop != Desktop::Any && movable && !is_quake;
        if is_quake && movable && !is(w, sel!(isKeyWindow)) {
            // This makes it forget its desktop, so that it opens on the one its screen shows.
            // Fetching it would take it to the screen with the keyboard first
            tell(w, sel!(orderOut:));
        }
        let behavior: usize = msg_send![w, collectionBehavior];
        if fetch {
            let _: () = msg_send![w, setCollectionBehavior: behavior | MOVES_TO_ACTIVE_SPACE];
        }
        if movable {
            change_screen(w, s.monitor);
        }
        if movable && is_quake {
            snap(w, false);
        }
        let to: NSRect = msg_send![w, frame];
        let slides = s.slide > 0 && hidden && movable;
        if slides {
            let _: () = msg_send![w, setFrameOrigin: NSPoint::new(to.origin.x, to.origin.y + to.size.height)];
        }
        tray::unhide();
        if is(w, sel!(isMiniaturized)) {
            tell(w, sel!(deminiaturize:));
        }
        let _: () = msg_send![&*app, activateIgnoringOtherApps: true];
        tell(w, sel!(makeKeyAndOrderFront:));
        if slides {
            let _: () = msg_send![class!(NSAnimationContext), beginGrouping];
            let c: Retained<AnyObject> = msg_send![class!(NSAnimationContext), currentContext];
            let _: () = msg_send![&*c, setDuration: f64::from(s.slide) / 1000.0];
            let moving: Retained<AnyObject> = msg_send![w, animator];
            let _: () = msg_send![&*moving, setFrame: to, display: true];
            let _: () = msg_send![class!(NSAnimationContext), endGrouping];
        }
        if fetch {
            let _: () = msg_send![w, setCollectionBehavior: behavior];
        }
    }
}

/// The top of a screen, as wide as that is. Unless the window is `new`, it keeps the height someone gave it.
fn top_of(room: NSRect, height: Option<f64>) -> NSRect {
    let h = height.unwrap_or((room.size.height / 2.0).round()).min(room.size.height);
    let mut r = room;
    r.origin.y += room.size.height - h;
    r.size.height = h;
    r
}

fn snap(w: &AnyObject, new: bool) {
    // Safe: these are the types of those methods, and this is the main thread
    unsafe {
        let frame: NSRect = objc2::msg_send![w, frame];
        let screen: Option<Retained<AnyObject>> = screen_of(frame).or_else(|| objc2::msg_send![objc2::class!(NSScreen), mainScreen]);
        let Some(screen) = screen else { return };
        let to = top_of(objc2::msg_send![&*screen, visibleFrame], (!new).then_some(frame.size.height));
        let _: () = objc2::msg_send![w, setFrame: to, display: true];
    }
}

/// What another Sashlight was started with, for the one that has the windows.
pub fn describe(args: &[String], cwd: Option<&str>, actions: &[Action], name: &str) -> Value {
    json!({ "args": args, "cwd": cwd, "name": name, "actions": actions.iter().map(Action::to_json).collect::<Vec<_>>() })
}

pub fn open_described(v: &Value, near: Option<egui::Pos2>) {
    let args: Vec<String> = v["args"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(Into::into)).collect();
    let Ok(cli::Parsed::Run(mut cli)) = cli::parse(&args, v["cwd"].as_str()) else { return };
    cli.actions = v["actions"].as_array().into_iter().flatten().filter_map(|a| Action::from_json(a).ok()).collect();
    open(Request { cli, name: v["name"].as_str().unwrap_or("").into(), near, from_outside: true, ..Default::default() });
}

/// Decides when a window may draw. On average that is as often as its screen shows something new, but
/// a few frames may come at once, so that what was typed is seen without waiting for the next turn.
struct Pace {
    left: f64,
    at: Instant,
    /// How long the screen shows a frame.
    turn: Duration,
    /// One had to wait until then.
    owed: Option<Instant>,
}

impl Pace {
    const BURST: f64 = 3.0;

    fn new() -> Self {
        Pace { left: Self::BURST, at: Instant::now(), turn: Duration::from_micros(16_667), owed: None }
    }

    /// Take a turn if there is one left.
    fn may_draw(&mut self, now: Instant) -> bool {
        let new = now.saturating_duration_since(self.at).as_secs_f64() / self.turn.as_secs_f64();
        self.left = (self.left + new).min(Self::BURST);
        self.at = now;
        // Timers can be a hair early
        let may = self.left > 0.99;
        if may {
            self.left -= 1.0;
        }
        self.owed = (!may).then(|| now + self.turn.mul_f64(1.0 - self.left));
        may
    }
}

/// The app in a window, which says so when it is gone.
struct Hosted(App, Rc<Cell<bool>>);

impl eframe::App for Hosted {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.0.raw_input_hook(ctx, raw);
    }
    fn logic(&mut self, ctx: &egui::Context, f: &mut eframe::Frame) {
        self.0.logic(ctx, f);
    }
    fn ui(&mut self, ui: &mut egui::Ui, f: &mut eframe::Frame) {
        eframe::App::ui(&mut self.0, ui, f);
    }
    fn clear_color(&self, v: &egui::Visuals) -> [f32; 4] {
        self.0.clear_color(v)
    }
    fn persist_egui_memory(&self) -> bool {
        self.0.persist_egui_memory()
    }
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        // Quitting the app doesn't ask windows to close, so this is the only chance
        let ctx = self.0.bridge.ctx.lock().unwrap().clone();
        if let Some(ctx) = ctx {
            self.0.save_on_quit(&ctx);
        }
    }
}

impl Drop for Hosted {
    fn drop(&mut self) {
        self.1.set(true);
    }
}

/// A window, or something that can become one. eframe can only make these before the event loop
/// runs, so there is a supply of them. They hold next to nothing until `resumed` is called.
struct Window {
    app: Wrapper<EframeWinitApplication<'static>>,
    contents: Rc<Cell<Option<(egui::ViewportBuilder, crate::Create)>>>,
    id: Rc<Cell<Option<WindowId>>>,
    /// As in `ipc::Window`.
    key: Rc<Cell<Option<u32>>>,
    ended: Rc<Cell<bool>>,
    gl: Rc<OnceCell<Retained<AnyObject>>>,
    winit: Rc<OnceCell<Weak<winit::window::Window>>>,
    /// When it wants to be woken.
    flow: ControlFlow,
    pace: Pace,
    /// When it wants to be drawn. eframe's own way doesn't tell which window it was.
    asked: Asked,
}

type Asked = Arc<Mutex<Vec<UserEvent>>>;

const SUPPLY: usize = 999;

impl Window {
    fn new(event_loop: &EventLoop<UserEvent>, icon: &Arc<egui::IconData>) -> Self {
        let asked = Asked::default();
        let bridge = Arc::new(Bridge::default());
        let contents: Rc<Cell<Option<(egui::ViewportBuilder, crate::Create)>>> = Default::default();
        let create: Rc<Cell<Option<crate::Create>>> = Default::default();
        let (id, ended): (Rc<Cell<_>>, Rc<Cell<_>>) = Default::default();
        let gl: Rc<OnceCell<_>> = Default::default();
        let winit: Rc<OnceCell<_>> = Default::default();
        let key: Rc<Cell<Option<u32>>> = Default::default();
        let mut options = crate::options(egui::ViewportBuilder::default().with_icon(icon.clone()));
        options.window_builder = Some(Box::new({
            let (contents, create, icon) = (contents.clone(), create.clone(), icon.clone());
            move |_| {
                let (viewport, c) = contents.take().expect("a window is given its contents first");
                create.set(Some(c));
                viewport.with_icon(icon)
            }
        }));
        let creator = {
            let (asked, proxy) = (asked.clone(), event_loop.create_proxy());
            let (bridge, id, ended, gl, key, winit) = (bridge.clone(), id.clone(), ended.clone(), gl.clone(), key.clone(), winit.clone());
            move |cc: &eframe::CreationContext<'_>| {
                id.set(window_id(cc));
                if let Some(w) = cc.winit_window() {
                    let _ = winit.set(Arc::downgrade(w));
                }
                if let Some(c) = current_gl() {
                    let _ = gl.set(c);
                }
                let app = create.take().expect("the window was built first")(cc, bridge)?;
                key.set(app.key());
                let proxy = Mutex::new(proxy);
                cc.egui_ctx.set_request_repaint_callback(move |i| {
                    let event = || UserEvent::RequestRepaint {
                        viewport_id: i.viewport_id,
                        when: Instant::now() + i.delay,
                        cumulative_pass_nr: i.current_cumulative_pass_nr,
                    };
                    asked.lock().unwrap().push(event());
                    // Just to wake up
                    let _ = proxy.lock().unwrap().send_event(event());
                });
                Ok(Box::new(Hosted(app, ended)) as Box<dyn eframe::App>)
            }
        };
        let inner = eframe::create_native("sashlight", options, Box::new(creator), event_loop);
        let app = Wrapper { inner, bridge, mods: Default::default(), alt_types: false };
        Window { app, contents, id, key, ended, gl, winit, flow: ControlFlow::Wait, pace: Pace::new(), asked }
    }

    /// The `NSWindow`.
    fn ns(&self) -> Option<&AnyObject> {
        // Safe: that is what winit's ids are, and it lives as long as this does
        self.id.get().filter(|_| !self.ended.get()).map(|id| unsafe { &*(u64::from(id) as *const AnyObject) })
    }

    /// egui doesn't ask macOS whether a window is still minimized, and draws nothing until it knows.
    fn notice_restored(&self) {
        let (Some(w), Some(ctx)) = (self.ns(), self.app.bridge.ctx.lock().unwrap().clone()) else { return };
        if ctx.input(|i| i.viewport().minimized) != Some(true) {
            return;
        }
        // Safe: that is what the method returns
        let there: bool = unsafe { objc2::msg_send![w, isMiniaturized] };
        if !there {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        }
    }

    /// Say which Option keys are Alt, now that one may be held and before the key that goes with it.
    fn set_option_key(&mut self, m: &winit::event::Modifiers) {
        use winit::keyboard::ModifiersKeyState::Pressed;
        use winit::platform::macos::{OptionAsAlt as Keys, WindowExtMacOS};
        if !m.state().alt_key() {
            self.app.alt_types = false;
            return;
        }
        let b = &self.app.bridge;
        // Text fields aren't terminals, and work as in other apps
        let in_terminal = b.capture.load(std::sync::atomic::Ordering::Relaxed);
        let alt = match *b.option_as_alt.lock().unwrap() {
            _ if !in_terminal => Keys::None,
            OptionAsAlt::Auto if layout::needs_option() => Keys::None,
            OptionAsAlt::Auto | OptionAsAlt::Left => Keys::OnlyLeft,
            OptionAsAlt::Right => Keys::OnlyRight,
            OptionAsAlt::Both => Keys::Both,
            OptionAsAlt::None => Keys::None,
        };
        self.app.alt_types = match alt {
            Keys::OnlyLeft => m.lalt_state() != Pressed,
            Keys::OnlyRight => m.ralt_state() != Pressed,
            Keys::Both => false,
            Keys::None => true,
        };
        if let Some(w) = self.winit.get().and_then(Weak::upgrade) {
            w.set_option_as_alt(alt);
        }
    }

    /// Whether to draw now. If not, `draw_owed` asks again.
    fn may_draw(&mut self) -> bool {
        // While its size changes, the picture has to follow at once
        let resizing = self.ns().is_some_and(|w| is(w, sel!(inLiveResize)));
        self.pace.may_draw(Instant::now()) || resizing
    }

    fn draw_owed(&mut self) {
        if self.pace.owed.is_some_and(|t| t <= Instant::now()) {
            self.pace.owed = None;
            if let Some(w) = self.winit.get().and_then(Weak::upgrade) {
                w.request_redraw();
            }
        }
    }

    /// It may be on another screen now.
    fn learn_pace(&mut self) {
        let rate = self.winit.get().and_then(Weak::upgrade).and_then(|w| w.current_monitor()).and_then(|m| m.refresh_rate_millihertz());
        if let Some(r) = rate.filter(|r| *r >= 20_000) {
            self.pace.turn = Duration::from_secs_f64(1000.0 / f64::from(r));
        }
    }

    /// Have it deal with something. Each window has its own OpenGL context, which eframe takes to be
    /// the current one. It would otherwise draw with another window's textures, or delete them.
    fn run(&mut self, el: &ActiveEventLoop, f: impl FnOnce(&mut Wrapper<EframeWinitApplication<'static>>)) {
        if let Some(gl) = self.gl.get()
            && current_gl().is_none_or(|c| !std::ptr::eq(&*c, &**gl))
        {
            // Safe: it is an NSOpenGLContext, used on the thread it was made on
            unsafe { objc2::msg_send![&**gl, makeCurrentContext] }
        }
        f(&mut self.app);
        self.flow = el.control_flow();
    }
}

fn current_gl() -> Option<Retained<AnyObject>> {
    // Safe: that is what the method returns
    unsafe { objc2::msg_send![objc2::class!(NSOpenGLContext), currentContext] }
}

/// The one winit uses in its events: the address of the `NSWindow`.
fn window_id(cc: &eframe::CreationContext) -> Option<WindowId> {
    let RawWindowHandle::AppKit(h) = cc.window_handle().ok()?.as_raw() else { return None };
    // Safe: eframe has just made this view, and we are on its thread
    let window: *mut AnyObject = unsafe { objc2::msg_send![h.ns_view.cast::<AnyObject>().as_ref(), window] };
    (!window.is_null()).then(|| WindowId::from(window as u64))
}

/// All windows of the app, so that they share an icon in the Dock.
struct Host {
    supply: Vec<Window>,
    windows: Vec<Window>,
}

impl Host {
    fn each(&mut self, el: &ActiveEventLoop, f: impl Fn(&mut Wrapper<EframeWinitApplication<'static>>)) {
        for w in &mut self.windows {
            w.run(el, &f);
        }
        self.settle(el);
    }

    /// After every event: let go of closed windows, open new ones, and work out when to wake up.
    fn settle(&mut self, el: &ActiveEventLoop) {
        loop {
            // One that is asked anything after this would end the whole event loop
            self.windows.retain(|w| !w.ended.get());
            for a in ASKS.take() {
                match a {
                    Ask::Summon(s) => self.summon(&s),
                    Ask::PutAway(k) => {
                        if let Some(w) = self.windows.iter().find(|w| w.key.get() == Some(k)).and_then(Window::ns) {
                            go(w, true, self.others(w));
                        }
                    }
                    Ask::Reopen => self.reopen(),
                    Ask::AllBack if is(&ns_app(), sel!(isHidden)) => tray::unhide(),
                    Ask::AllBack => self.away().for_each(|w| tell(w, sel!(orderFront:))),
                }
            }
            let asked = REQUESTS.take();
            if asked.is_empty() {
                break;
            }
            for r in asked {
                self.open(el, r);
            }
        }
        if self.windows.is_empty() {
            el.exit();
        }
        let next = self.windows.iter().filter_map(|w| match w.flow {
            ControlFlow::Poll => Some(Instant::now()),
            ControlFlow::Wait => None,
            ControlFlow::WaitUntil(t) => Some(t),
        });
        let next = next.chain(self.windows.iter().filter_map(|w| w.pace.owed));
        el.set_control_flow(next.min().map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    /// Whether more windows can be seen than this one.
    fn others(&self, w: &AnyObject) -> bool {
        self.windows.iter().filter_map(Window::ns).any(|o| !std::ptr::eq(o, w) && is(o, sel!(isVisible)))
    }

    /// The windows that are hidden in the menu bar. The quake window isn't, as it has a key of its own.
    fn away(&self) -> impl Iterator<Item = &AnyObject> {
        self.windows.iter().filter_map(Window::ns).filter(|w| is_away(w) && !std::ptr::eq(*w, QUAKE.get()))
    }

    /// macOS brings back a window from the Dock by itself, but doesn't know about hidden ones.
    fn reopen(&self) {
        let nothing = self.windows.iter().filter_map(Window::ns).all(is_away);
        if nothing && let Some(w) = ipc::windows().iter().find(|w| !w.is_quake() && self.ns(w).is_some()) {
            summon(tray::to(w.id, false));
        }
    }

    /// When the whole app was hidden for the quake window, that shouldn't come back along with another one.
    fn keep_quake_away(&self, all: &[ipc::Window], unless: Option<&AnyObject>) {
        if is(&ns_app(), sel!(isHidden)) {
            let quake = all.iter().filter(|w| w.is_quake()).filter_map(|w| self.ns(w));
            quake.filter(|q| unless.is_none_or(|u| !std::ptr::eq(*q, u))).for_each(|q| tell(q, sel!(orderOut:)));
        }
    }

    fn ns(&self, w: &ipc::Window) -> Option<&AnyObject> {
        self.windows.iter().find(|m| m.key.get() == w.key()).and_then(Window::ns)
    }

    fn summon(&self, s: &Summon) {
        let mut all = ipc::windows();
        all.retain(|w| self.ns(w).is_some());
        let here = |w: &ipc::Window| self.ns(w).is_some_and(|n| is(n, sel!(isOnActiveSpace)) || !is(n, sel!(isVisible)));
        if let Some(found) = s.choose(&all, here)
            && let Some(w) = self.ns(found)
        {
            if s.toggle && is(&ns_app(), sel!(isActive)) && is(w, sel!(isKeyWindow)) {
                return go(w, found.is_quake(), self.others(w));
            }
            self.keep_quake_away(&all, Some(w));
            come(w, s, found.is_quake());
        } else {
            // One that was asked for by number isn't called that
            let name = s.name.clone().filter(|n| n.parse::<i64>().is_err()).unwrap_or_default();
            open(Request { name, from_outside: true, ..Default::default() });
        }
    }

    fn open(&mut self, el: &ActiveEventLoop, r: Request) {
        let is_quake = r.name == crate::quake::NAME;
        if r.from_outside && !is_quake {
            self.keep_quake_away(&ipc::windows(), None);
            tray::unhide();
        }
        let Some(mut w) = self.supply.pop() else {
            eprintln!("sashlight: too many windows were opened. Quit and start again to open more");
            return;
        };
        let settings = Settings::load();
        let placed = r.restore.is_some() || r.cli.pos.is_some() || settings.globals.initial_position.contains(',');
        let (mut viewport, create) = crate::prepare(settings, r.cli, r.name, r.tab.map(|t| (t, None)), r.restore);
        if let Some(p) = r.near.filter(|_| !placed) {
            viewport = viewport.with_position(p);
        }
        w.contents.set(Some((viewport, create)));
        w.run(el, |w| w.resumed(el));
        if let Some(n) = w.ns() {
            tray::take_minimized(n);
        }
        if let Some(n) = w.ns().filter(|_| is_quake) {
            // It isn't where it should be yet, so have it come again from there
            tell(n, sel!(orderOut:));
            unbind(n);
            let s = Summon { toggle: false, ..Summon::quake() };
            change_screen(n, s.monitor);
            snap(n, true);
            summon(s);
        }
        if r.from_outside
            && !is_quake
            && let Some(c) = &*w.app.bridge.ctx.lock().unwrap()
        {
            c.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        self.windows.push(w);
    }
}

impl ApplicationHandler<UserEvent> for Host {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        self.settle(el);
    }
    fn new_events(&mut self, el: &ActiveEventLoop, c: StartCause) {
        // The first comes before there are windows
        if c == StartCause::Init {
            return;
        }
        let now = Instant::now();
        for w in &mut self.windows {
            w.draw_owed();
            // All that eframe does here is draw what is due
            let due = match w.flow {
                ControlFlow::Poll => true,
                ControlFlow::Wait => false,
                ControlFlow::WaitUntil(t) => t <= now,
            };
            if due {
                w.run(el, |w| w.new_events(el, c));
            }
        }
        self.settle(el);
    }
    fn user_event(&mut self, el: &ActiveEventLoop, e: UserEvent) {
        let mut known = false;
        for w in &mut self.windows {
            let asked = std::mem::take(&mut *w.asked.lock().unwrap());
            for e in asked {
                known = true;
                w.run(el, |w| w.user_event(el, e));
            }
        }
        if known {
            return self.settle(el);
        }
        // Someone else's, or already dealt with. The wrong windows draw once too often at worst
        let UserEvent::RequestRepaint { viewport_id, when, cumulative_pass_nr } = e;
        self.each(el, |w| w.user_event(el, UserEvent::RequestRepaint { viewport_id, when, cumulative_pass_nr }));
    }
    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, e: WindowEvent) {
        if let Some(w) = self.windows.iter_mut().find(|w| w.id.get() == Some(id)) {
            use WindowEvent::{Focused, KeyboardInput, MouseInput, Moved, Occluded, RedrawRequested, ScaleFactorChanged};
            if matches!(e, Occluded(false) | Focused(true) | KeyboardInput { .. } | MouseInput { .. }) {
                w.notice_restored();
            }
            if matches!(e, Focused(true) | Moved(_) | ScaleFactorChanged { .. }) {
                w.learn_pace();
            }
            if matches!(e, RedrawRequested) && !w.may_draw() {
                return self.settle(el);
            }
            if let WindowEvent::ModifiersChanged(m) = &e {
                w.set_option_key(m);
            }
            w.run(el, |w| w.window_event(el, id, e));
        }
        self.settle(el);
    }
    fn exiting(&mut self, el: &ActiveEventLoop) {
        // On Cmd+Q this is the last we hear
        for w in &mut self.windows {
            w.run(el, |w| w.exiting(el));
        }
        self.windows.clear();
    }
}

/// Open the first window, and stay until the last one closes.
pub fn run(
    settings: Settings,
    cli: Cli,
    name: String,
    adopted: Adopted,
    restore: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    // What we need of these is read again for every window
    drop(settings);
    repeat_keys();
    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    let icon = Arc::new(icon());
    tray::listen_to_dock();
    crate::notices::listen();
    let supply = (0..SUPPLY).map(|_| Window::new(&event_loop, &icon)).collect();
    open(Request { cli, name, tab: adopted.map(|a| a.0), restore, ..Default::default() });
    event_loop.run_app(&mut Host { supply, windows: vec![] })?;
    Ok(())
}

pub mod activate {
    /// Windows on macOS can take the focus on their own.
    pub struct Activator;

    pub fn given() -> Option<String> {
        None
    }

    impl Activator {
        /// # Safety
        /// None needed. On Linux the window has to outlive this.
        pub unsafe fn new<W>(_: &W) -> Option<Self> {
            None
        }
        pub fn listen(&mut self) {}
        pub fn activate(&self, _: String) {}
        pub fn request(&mut self) -> Option<String> {
            None
        }
    }
}

pub mod appearance {
    /// winit knows whether the desktop is light, so this isn't asked.
    pub fn light() -> bool {
        false
    }
    pub fn watch(_: impl Fn() + Send + 'static) {}
}

/// The icon in the menu bar, from which windows can be found and brought back.
pub mod tray {
    use super::*;
    use objc2::runtime::{Bool, Imp, NSObject, Sel};
    use objc2::{class, define_class, msg_send};
    use objc2_foundation::NSString;

    pub const WORKSPACE: &str = "";

    thread_local! {
        static SHOWN: RefCell<Option<(Retained<AnyObject>, Retained<Target>)>> = const { RefCell::new(None) };
        static TAKES_MINIMIZED: Cell<bool> = const { Cell::new(false) };
    }

    define_class!(
        // Safe: NSObject asks nothing of its subclasses, and this has no Drop
        #[unsafe(super(NSObject))]
        #[name = "SashlightMenuBar"]
        struct Target;

        impl Target {
            #[unsafe(method(menuNeedsUpdate:))]
            fn needs_update(&self, menu: &AnyObject) {
                fill(menu, self, &ipc::windows());
            }
            #[unsafe(method(choose:))]
            fn choose(&self, item: &AnyObject) {
                // Safe: that is what the method returns
                match unsafe { msg_send![item, tag] } {
                    0isize => open(Request { from_outside: true, ..Default::default() }),
                    id => summon(to(id.unsigned_abs() as u64, ipc::windows().iter().any(|w| w.id == id as u64 && w.is_quake()))),
                }
                hotkeys::wake();
            }
        }
    );

    /// How to go to the window with this number.
    pub(super) fn to(id: u64, is_quake: bool) -> Summon {
        if is_quake {
            return Summon { toggle: false, ..Summon::quake() };
        }
        Summon { name: Some(id.to_string()), desktop: Desktop::Any, monitor: Monitor::Any, toggle: false, slide: 0 }
    }

    /// Have the icon there or not, and hide minimized windows in it or not. Every window asks for the same.
    pub fn want(on: bool, minimized: bool) {
        if cfg!(test) {
            return;
        }
        TAKES_MINIMIZED.set(minimized);
        SHOWN.with_borrow_mut(|shown| {
            // Safe: these are the types of those methods, and windows are on the main thread
            unsafe {
                let bar: Retained<AnyObject> = msg_send![class!(NSStatusBar), systemStatusBar];
                if !on && let Some((item, _)) = shown.take() {
                    let _: () = msg_send![&*bar, removeStatusItem: &*item];
                } else if on && shown.is_none() {
                    const SQUARE: f64 = -2.0;
                    let item: Retained<AnyObject> = msg_send![&*bar, statusItemWithLength: SQUARE];
                    let button: Option<Retained<AnyObject>> = msg_send![&*item, button];
                    if let Some(b) = button {
                        let _: () = msg_send![&*b, setImage: image().as_deref()];
                        let _: () = msg_send![&*b, setToolTip: ns_string!("Sashlight")];
                    }
                    let target: Retained<Target> = msg_send![<Target as objc2::ClassType>::class(), new];
                    let menu: Retained<AnyObject> = msg_send![class!(NSMenu), new];
                    let _: () = msg_send![&*menu, setDelegate: &*target];
                    let _: () = msg_send![&*item, setMenu: &*menu];
                    *shown = Some((item, target));
                }
            }
        });
    }

    /// What is in the menu, with the number of each window. New ones start at 1.
    fn entries(windows: &[ipc::Window]) -> Vec<(String, isize)> {
        let mut out: Vec<_> = ipc::labels(windows).into_iter().zip(windows.iter().map(|w| w.id as isize)).collect();
        out.push(("New window".into(), 0));
        out
    }

    fn fill(menu: &AnyObject, target: &Target, windows: &[ipc::Window]) {
        // Safe: these are the types of those methods, and menus are on the main thread
        unsafe {
            let _: () = msg_send![menu, removeAllItems];
            for (label, id) in entries(windows) {
                if id == 0 && !windows.is_empty() {
                    let line: Retained<AnyObject> = msg_send![class!(NSMenuItem), separatorItem];
                    let _: () = msg_send![menu, addItem: &*line];
                }
                let item: Retained<AnyObject> =
                    msg_send![menu, addItemWithTitle: &*NSString::from_str(&label), action: sel!(choose:), keyEquivalent: ns_string!("")];
                let _: () = msg_send![&*item, setTarget: target];
                let _: () = msg_send![&*item, setTag: id];
            }
        }
    }

    fn png() -> Option<Vec<u8>> {
        // Twice the size it is shown at, for sharp screens
        let i = crate::icon::draw_svg(include_bytes!("../macos/menubar.svg"), 36)?;
        let data = i.pixels().iter().flat_map(|p| p.to_srgba_unmultiplied()).collect();
        let mut out = std::io::Cursor::new(vec![]);
        image::RgbaImage::from_raw(i.width() as u32, i.height() as u32, data)?.write_to(&mut out, image::ImageFormat::Png).ok()?;
        Some(out.into_inner())
    }

    /// Only its shape counts. macOS gives it the color of the menu bar.
    fn image() -> Option<Retained<AnyObject>> {
        let png = png()?;
        // Safe: these are the types of those methods, and the data is copied
        unsafe {
            let data: Retained<AnyObject> =
                msg_send![class!(NSData), dataWithBytes: png.as_ptr().cast::<std::ffi::c_void>(), length: png.len()];
            let image: Option<Retained<AnyObject>> = msg_send![msg_send![class!(NSImage), alloc], initWithData: &*data];
            let image = image?;
            let _: () = msg_send![&*image, setSize: objc2_foundation::NSSize::new(18.0, 18.0)];
            let _: () = msg_send![&*image, setTemplate: true];
            Some(image)
        }
    }

    /// Minimizing this window hides it in the menu bar, if that is wanted. This way that also goes for
    /// the button in the title bar.
    pub(super) fn take_minimized(w: &AnyObject) {
        type Miniaturize = extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject);
        extern "C-unwind" fn miniaturize(w: &AnyObject, _: Sel, sender: *mut AnyObject) {
            if TAKES_MINIMIZED.get() && !std::ptr::eq(w, QUAKE.get()) && !is_full_screen(w) {
                return tell(w, sel!(orderOut:));
            }
            // Safe: what would have happened without this method, which is only there for windows
            unsafe { msg_send![super(w, class!(NSWindow)), miniaturize: sender] }
        }
        static ONCE: std::sync::Once = std::sync::Once::new();
        // Safe: `Miniaturize` is the type of that method
        ONCE.call_once(|| unsafe { override_window(w, sel!(miniaturize:), std::mem::transmute::<Miniaturize, Imp>(miniaturize)) });
    }

    /// Hear about clicks on the icon in the Dock, which winit doesn't tell.
    pub(super) fn listen_to_dock() {
        type Reopen = extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject, Bool) -> Bool;
        extern "C-unwind" fn reopen(_: &AnyObject, _: Sel, _: *mut AnyObject, _: Bool) -> Bool {
            ask(Ask::Reopen);
            hotkeys::wake();
            // Go on as usual
            Bool::YES
        }
        // Safe: winit's class doesn't have that method, and these are the types that Apple gives for it
        unsafe {
            let delegate: Option<Retained<AnyObject>> = msg_send![&*ns_app(), delegate];
            if let Some(d) = delegate {
                let class: *const objc2::runtime::AnyClass = d.class();
                let types = if cfg!(target_arch = "aarch64") { c"B@:@B" } else { c"c@:@c" };
                let f = std::mem::transmute::<Reopen, Imp>(reopen);
                objc2::ffi::class_addMethod(class.cast_mut(), sel!(applicationShouldHandleReopen:hasVisibleWindows:), f, types.as_ptr());
            }
        }
    }

    /// Show windows that were hidden because they were minimized.
    pub fn all_back() {
        ask(Ask::AllBack);
    }

    /// Undo what `globalSummon` or Cmd+H did. Until then no window can take the focus.
    pub fn unhide() {
        let app = ns_app();
        if is(&app, sel!(isHidden)) {
            tell(&app, sel!(unhide:));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_menu_lists_windows() {
            let w = |id, title: &str| ipc::Window::example(id, "", title);
            assert_eq!(entries(&[]), [("New window".to_string(), 0)]);
            let all = entries(&[w(4, "vim"), w(2, "my_file")]);
            assert_eq!(all, [("vim".to_string(), 4), ("my_file".to_string(), 2), ("New window".to_string(), 0)]);
        }

        #[test]
        fn the_icon_has_a_shape() {
            let i = image::load_from_memory(&png().unwrap()).unwrap().to_rgba8();
            assert_eq!(i.dimensions(), (36, 36));
            let seen = i.pixels().filter(|p| p.0[3] > 128).count();
            assert!((200..900).contains(&seen), "{seen}");
        }
    }
}

/// The keyboard layout that is chosen in macOS.
mod layout {
    use std::ffi::c_void;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        static kTISPropertyUnicodeKeyLayoutData: *const c_void;
        fn TISCopyCurrentKeyboardLayoutInputSource() -> *const c_void;
        fn TISGetInputSourceProperty(source: *const c_void, name: *const c_void) -> *const c_void;
        fn CFDataGetBytePtr(data: *const c_void) -> *const c_void;
        fn CFRelease(what: *const c_void);
        fn LMGetKbdType() -> u8;
        fn UCKeyTranslate(
            layout: *const c_void,
            key: u16,
            action: u16,
            mods: u32,
            keyboard: u32,
            options: u32,
            dead: *mut u32,
            room: usize,
            len: *mut usize,
            out: *mut u16,
        ) -> i32;
    }

    /// Whether a symbol like @ or [ can only be typed with Option, as on German keyboards.
    pub fn needs_option() -> bool {
        const SHIFT: u32 = 2;
        const NO_DEAD_KEYS: u32 = 1;
        let mut typed = vec![];
        // Safe: these are the types in Apple's headers, and this is the main thread. The layout is only
        // used while we hold on to its source
        unsafe {
            let source = TISCopyCurrentKeyboardLayoutInputSource();
            if source.is_null() {
                return false;
            }
            let data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
            if !data.is_null() {
                let layout = CFDataGetBytePtr(data);
                // All keys with characters, other than those on the number pad
                for (key, mods) in (0..=50).flat_map(|k| [(k, 0), (k, SHIFT)]) {
                    let (mut dead, mut len, mut out) = (0, 0, [0u16; 8]);
                    let r = UCKeyTranslate(
                        layout,
                        key,
                        0,
                        mods,
                        LMGetKbdType().into(),
                        NO_DEAD_KEYS,
                        &mut dead,
                        out.len(),
                        &mut len,
                        out.as_mut_ptr(),
                    );
                    if r == 0 && len == 1 {
                        typed.push(out[0]);
                    }
                }
            }
            CFRelease(source);
        }
        lacks_symbols(&typed)
    }

    fn lacks_symbols(typed: &[u16]) -> bool {
        // A layout that can't be read says nothing
        !typed.is_empty() && ('!'..='~').any(|c| c.is_ascii_punctuation() && !typed.contains(&(c as u16)))
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn some_layouts_need_option() {
            let needs = |t: &str| super::lacks_symbols(&t.encode_utf16().collect::<Vec<_>>());
            let us = "`1234567890-=[]\\;',./~!@#$%^&*()_+{}|:\"<>?abc";
            assert!(!needs(us));
            // As on British keyboards
            assert!(needs(&us.replace('#', "£")));
            assert!(!needs(""));
        }
    }
}

/// Keys that work in every app, as long as we run. Carbon is old, but still the only way that needs
/// no permission from the user.
pub mod hotkeys {
    use super::*;
    use crate::actions::{Chord, Mods};
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Id {
        signature: u32,
        id: u32,
    }
    #[repr(C)]
    struct Kind {
        class: u32,
        kind: u32,
    }
    type Ref = *mut c_void;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn GetApplicationEventTarget() -> Ref;
        fn RegisterEventHotKey(code: u32, mods: u32, id: Id, target: Ref, options: u32, out: *mut Ref) -> i32;
        fn UnregisterEventHotKey(key: Ref) -> i32;
        fn InstallEventHandler(
            target: Ref,
            handler: extern "C" fn(Ref, Ref, *mut c_void) -> i32,
            count: usize,
            kinds: *const Kind,
            data: *mut c_void,
            out: *mut Ref,
        ) -> i32;
        fn GetEventParameter(e: Ref, name: u32, kind: u32, actual: *mut u32, size: usize, used: *mut usize, out: *mut c_void) -> i32;
    }

    const fn code(s: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*s)
    }

    #[derive(Default)]
    struct Keys {
        wanted: Vec<(Chord, Summon)>,
        /// By position in `wanted`.
        taken: Vec<(usize, Ref)>,
        listening: bool,
        ctx: Option<egui::Context>,
    }
    thread_local!(static KEYS: RefCell<Keys> = RefCell::default());

    /// Have these keys and no others. Every window asks for the same.
    pub fn set(ctx: &egui::Context, wanted: Vec<(Chord, Summon)>) -> Result<(), String> {
        if cfg!(test) {
            return Ok(());
        }
        KEYS.with_borrow_mut(|k| {
            k.ctx = Some(ctx.clone());
            if k.wanted == wanted {
                return Ok(());
            }
            for (_, r) in k.taken.drain(..) {
                // Safe: it was registered below, and is forgotten now
                unsafe { UnregisterEventHotKey(r) };
            }
            k.wanted = wanted;
            // Safe: the types are those of Carbon's headers, and this is the main thread
            let target = unsafe { GetApplicationEventTarget() };
            if !k.listening {
                let kind = Kind { class: code(b"keyb"), kind: 5 };
                k.listening = unsafe { InstallEventHandler(target, pressed, 1, &kind, null_mut(), null_mut()) } == 0;
            }
            let mut refused = vec![];
            for (i, (c, _)) in k.wanted.iter().enumerate() {
                let mut r = null_mut();
                let id = Id { signature: code(b"Sash"), id: i as u32 };
                match key_code(&c.key) {
                    Some(n) if unsafe { RegisterEventHotKey(n, modifiers(c.mods), id, target, 0, &mut r) } == 0 => k.taken.push((i, r)),
                    _ => refused.push(c.display()),
                }
            }
            if refused.is_empty() { Ok(()) } else { Err(format!("macOS doesn't allow this key everywhere: {}", refused.join(", "))) }
        })
    }

    /// Have the host look at what it was asked. It does so after every event, so make one.
    pub fn wake() {
        KEYS.with_borrow(|k| k.ctx.iter().for_each(egui::Context::request_repaint));
    }

    extern "C" fn pressed(_: Ref, event: Ref, _: *mut c_void) -> i32 {
        let mut id = Id::default();
        // Safe: there is room for what is asked for
        let r = unsafe {
            GetEventParameter(
                event,
                code(b"----"),
                code(b"hkid"),
                null::<u32>() as *mut u32,
                size_of::<Id>(),
                null_mut(),
                (&raw mut id).cast(),
            )
        };
        if r == 0
            && let Some(s) = KEYS.with_borrow(|k| k.wanted.get(id.id as usize).map(|(_, s)| s.clone()))
        {
            summon(s);
            wake();
        }
        0
    }

    fn modifiers(m: Mods) -> u32 {
        [(m.win, 8), (m.shift, 9), (m.alt, 11), (m.ctrl, 12)].iter().filter(|(on, _)| *on).map(|(_, bit)| 1 << bit).sum()
    }

    /// The number of a key, which is its place on the keyboard. Letters are taken to be where they are in the US.
    fn key_code(key: &str) -> Option<u32> {
        const PLACES: &str = "a s d f h g z x c v § b q w e r y t 1 2 3 4 6 5 plus 9 7 minus 8 0 ] o u [ i p enter l j ' k ; \\ , / n m . tab space ` backspace";
        const OTHERS: [(&str, u32); 46] = [
            ("escape", 53),
            ("f1", 122),
            ("f2", 120),
            ("f3", 99),
            ("f4", 118),
            ("f5", 96),
            ("f6", 97),
            ("f7", 98),
            ("f8", 100),
            ("f9", 101),
            ("f10", 109),
            ("f11", 103),
            ("f12", 111),
            ("f13", 105),
            ("f14", 107),
            ("f15", 113),
            ("f16", 106),
            ("f17", 64),
            ("f18", 79),
            ("f19", 80),
            ("f20", 90),
            ("insert", 114),
            ("home", 115),
            ("pgup", 116),
            ("delete", 117),
            ("end", 119),
            ("pgdn", 121),
            ("left", 123),
            ("right", 124),
            ("down", 125),
            ("up", 126),
            ("numpad_decimal", 65),
            ("numpad_multiply", 67),
            ("numpad_plus", 69),
            ("numpad_divide", 75),
            ("numpad_enter", 76),
            ("numpad_minus", 78),
            ("numpad_0", 82),
            ("numpad_1", 83),
            ("numpad_2", 84),
            ("numpad_3", 85),
            ("numpad_4", 86),
            ("numpad_5", 87),
            ("numpad_6", 88),
            ("numpad_7", 89),
            ("numpad_8", 91),
        ];
        if key == "numpad_9" {
            return Some(92);
        }
        let place = PLACES.split(' ').position(|k| k == key).map(|i| i as u32);
        place.or_else(|| OTHERS.iter().find(|(k, _)| *k == key).map(|(_, n)| *n))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn keys_are_where_apple_put_them() {
            // From Carbon's Events.h
            for (k, n) in
                [("a", 0), ("b", 11), ("6", 22), ("5", 23), ("plus", 24), ("0", 29), ("enter", 36), ("\\", 42), ("tab", 48), ("`", 50)]
            {
                assert_eq!(key_code(k), Some(n), "{k}");
            }
            assert_eq!(key_code("backspace"), Some(51));
            assert_eq!(key_code("menu"), None);
            assert_eq!(modifiers(Chord::parse("cmd+alt+a").unwrap().mods), 0x900);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSSize;

    #[test]
    fn a_window_draws_at_once_but_no_more_than_the_screen() {
        let start = Instant::now();
        let mut p = Pace { left: Pace::BURST, at: start, turn: Duration::from_millis(10), owed: None };
        // What was typed, and the answer to it
        assert!(p.may_draw(start) && p.may_draw(start) && p.may_draw(start));
        assert!(!p.may_draw(start));
        assert_eq!(p.owed, Some(start + Duration::from_millis(10)));
        // Asking all the time, for a second
        let drawn = (1..=1000).filter(|i| p.may_draw(start + Duration::from_millis(*i))).count();
        assert!((99..=101).contains(&drawn), "{drawn}");
        // A long pause isn't saved up
        let later = start + Duration::from_secs(60);
        assert_eq!((0..9).filter(|_| p.may_draw(later)).count(), 3);
    }

    #[test]
    fn windows_keep_their_place_on_another_screen() {
        let r = |x, y, w, h| NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        let (big, small) = (r(0.0, 0.0, 1920.0, 1080.0), r(1920.0, 100.0, 1280.0, 720.0));
        // 100 from the left and 50 from the top on both
        assert_eq!(carried(r(100.0, 430.0, 800.0, 600.0), big, small), NSPoint::new(2020.0, 170.0));
        // It doesn't go below the bottom
        assert_eq!(carried(r(100.0, 0.0, 800.0, 600.0), big, small), NSPoint::new(2020.0, 100.0));
        // Too large: the top stays in reach
        assert_eq!(carried(r(100.0, 30.0, 1700.0, 1000.0), big, small), NSPoint::new(1920.0, -180.0));
        assert_eq!(top_of(small, None), r(1920.0, 460.0, 1280.0, 360.0));
        assert_eq!(top_of(small, Some(200.0)), r(1920.0, 620.0, 1280.0, 200.0));
        assert_eq!(top_of(small, Some(900.0)), small);
        assert!(has(big, NSPoint::new(0.0, 0.0)) && !has(big, NSPoint::new(1920.0, 5.0)));
    }
}
