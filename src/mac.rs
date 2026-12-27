//! Stand-ins for what the desktops on Linux need, with the same names as there.

use crate::cli::{self, Cli};
use crate::input::{Bridge, Wrapper};
use crate::settings::Settings;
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
use std::sync::Arc;
use std::time::Instant;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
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
}
thread_local!(static ASKS: RefCell<Vec<Ask>> = const { RefCell::new(vec![]) });

/// Bring a window to the front soon, or put it away. Also only from that thread.
pub fn summon(s: Summon) {
    ASKS.with_borrow_mut(|q| q.push(Ask::Summon(s)));
}

/// Hide the quake window, which `key` belongs to.
pub fn put_away(key: u32) {
    ASKS.with_borrow_mut(|q| q.push(Ask::PutAway(key)));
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
    use objc2::ffi::class_addMethod;
    use objc2::runtime::{AnyClass, Imp, Sel};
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
        let own = sel!(constrainFrameRect:toScreen:);
        // Safe: winit's class for windows doesn't have it, and gets it with the types of the method it stands in for
        unsafe {
            if let Some(m) = objc2::class!(NSWindow).instance_method(own) {
                let class: *const AnyClass = w.class();
                let types = objc2::ffi::method_getTypeEncoding(m);
                class_addMethod(class.cast_mut(), own, std::mem::transmute::<Limit, Imp>(limit), types);
            }
        }
    });
}

/// Bring a window to the front. The quake window goes to the top of the screen.
fn come(w: &AnyObject, s: &Summon, is_quake: bool) {
    use objc2::{class, msg_send};
    const MOVES_TO_ACTIVE_SPACE: usize = 1 << 1;
    const FULL_SCREEN: usize = 1 << 14;
    let app = ns_app();
    // Safe: these are the types of those methods, and this is the main thread
    unsafe {
        if !is(&app, sel!(isActive)) || app_in_front().is_some() {
            BEFORE.set(app_in_front());
        } else if !is(w, sel!(isKeyWindow)) {
            BEFORE.set(None);
        }
        let hidden = is(&app, sel!(isHidden)) || !is(w, sel!(isVisible));
        let style: usize = msg_send![w, styleMask];
        let movable = style & FULL_SCREEN == 0;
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

/// The app in a window, which says so when it is gone.
struct Hosted(App, Rc<Cell<bool>>);

impl eframe::App for Hosted {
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
    /// When it wants to be woken.
    flow: ControlFlow,
}

const SUPPLY: usize = 999;

impl Window {
    fn new(event_loop: &EventLoop<UserEvent>, icon: &Arc<egui::IconData>) -> Self {
        let bridge = Arc::new(Bridge::default());
        let contents: Rc<Cell<Option<(egui::ViewportBuilder, crate::Create)>>> = Default::default();
        let create: Rc<Cell<Option<crate::Create>>> = Default::default();
        let (id, ended): (Rc<Cell<_>>, Rc<Cell<_>>) = Default::default();
        let gl: Rc<OnceCell<_>> = Default::default();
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
            let (bridge, id, ended, gl, key) = (bridge.clone(), id.clone(), ended.clone(), gl.clone(), key.clone());
            move |cc: &eframe::CreationContext<'_>| {
                id.set(window_id(cc));
                if let Some(c) = current_gl() {
                    let _ = gl.set(c);
                }
                let app = create.take().expect("the window was built first")(cc, bridge)?;
                key.set(app.key());
                Ok(Box::new(Hosted(app, ended)) as Box<dyn eframe::App>)
            }
        };
        let inner = eframe::create_native("sashlight", options, Box::new(creator), event_loop);
        Window { app: Wrapper { inner, bridge, mods: Default::default() }, contents, id, key, ended, gl, flow: ControlFlow::Wait }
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
        el.set_control_flow(next.min().map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    /// Whether more windows can be seen than this one.
    fn others(&self, w: &AnyObject) -> bool {
        self.windows.iter().filter_map(Window::ns).any(|o| !std::ptr::eq(o, w) && is(o, sel!(isVisible)))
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
        let here = |w: &ipc::Window| self.ns(w).is_some_and(|n| is(n, sel!(isOnActiveSpace)) || is(n, sel!(isMiniaturized)));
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
        if c != StartCause::Init {
            self.each(el, |w| w.new_events(el, c));
        }
    }
    fn user_event(&mut self, el: &ActiveEventLoop, e: UserEvent) {
        // It doesn't say whose it is. The wrong ones draw once too often at worst
        let UserEvent::RequestRepaint { viewport_id, when, cumulative_pass_nr } = e;
        self.each(el, |w| w.user_event(el, UserEvent::RequestRepaint { viewport_id, when, cumulative_pass_nr }));
    }
    fn device_event(&mut self, el: &ActiveEventLoop, id: DeviceId, e: DeviceEvent) {
        self.each(el, |w| w.device_event(el, id, e.clone()));
    }
    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, e: WindowEvent) {
        if let Some(w) = self.windows.iter_mut().find(|w| w.id.get() == Some(id)) {
            use WindowEvent::{Focused, KeyboardInput, MouseInput, Occluded};
            if matches!(e, Occluded(false) | Focused(true) | KeyboardInput { .. } | MouseInput { .. }) {
                w.notice_restored();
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

/// There is no icon in the menu bar yet.
pub mod tray {
    pub const WORKSPACE: &str = "";

    pub fn want(_: bool) {}
    pub fn hide() -> bool {
        false
    }
    /// Undo what `globalSummon` or Cmd+H did. Until then no window can take the focus.
    pub fn unhide() {
        let app = super::ns_app();
        // Safe: these are the types of those methods, and windows are on the main thread
        unsafe {
            if objc2::msg_send![&*app, isHidden] {
                let _: () = objc2::msg_send![&*app, unhide: std::ptr::null::<super::AnyObject>()];
            }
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
        if r == 0 {
            KEYS.with_borrow(|k| {
                if let (Some((_, s)), Some(ctx)) = (k.wanted.get(id.id as usize), &k.ctx) {
                    summon(s.clone());
                    // The host looks at it after the next event, so make one
                    ctx.request_repaint();
                }
            });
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
