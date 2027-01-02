//! Sashlight: a Linux terminal in the style of Windows Terminal.

mod actions;
#[cfg(target_os = "linux")]
mod activate;
mod app;
#[cfg(target_os = "linux")]
mod appearance;
mod boxdraw;
mod cli;
mod clip;
#[cfg(target_os = "linux")]
mod display;
mod drop;
mod extensions;
mod hlsl;
mod icon;
mod input;
mod ipc;
#[cfg(target_os = "macos")]
mod mac;
mod menu;
mod notices;
mod palette;
mod pane;
mod place;
mod quake;
mod session;
mod settings;
mod settings_ui;
mod shader;
mod sixel;
mod snapshot;
mod snippets;
mod state;
mod status;
mod summon;
mod sys;
mod text;
mod transfer;
#[cfg(target_os = "linux")]
mod tray;
mod tree;
#[cfg(test)]
mod ui_tests;
#[cfg(target_os = "linux")]
mod x11;

use actions::Action;
use app::Origin;
use eframe::egui;
#[cfg(target_os = "macos")]
use mac::{activate, appearance, tray};
use serde_json::Value;
use settings::{LaunchMode, Windowing};
use std::process::ExitCode;
use std::sync::Arc;

fn main() -> ExitCode {
    #[cfg(target_os = "macos")]
    mac::enter_app();
    // Safe: nothing else is running yet
    #[cfg(target_os = "linux")]
    unsafe {
        display::settle()
    };
    let adopted = match transfer::receive_from_parent() {
        Some(Err(e)) => {
            eprintln!("sashlight: could not take over the tab: {e}");
            return ExitCode::FAILURE;
        }
        Some(Ok((p, s))) => Some((p, Some(s))),
        None => None,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cwd = std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned());
    #[cfg(target_os = "macos")]
    let cwd_given = cwd.clone();
    let mut cli = match cli::parse(&args, cwd.as_deref()) {
        Ok(cli::Parsed::Run(c)) => c,
        Ok(cli::Parsed::Print(t)) => {
            print!("{t}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("sashlight: {e}");
            return ExitCode::from(2);
        }
    };
    // Actions handed over by the window that launched us
    if let Ok(t) = std::env::var("SASHLIGHT_STARTUP") {
        // Safe: nothing else is running yet
        unsafe { std::env::remove_var("SASHLIGHT_STARTUP") };
        if let Ok(Value::Array(a)) = serde_json::from_str(&t) {
            cli.actions.extend(a.iter().filter_map(|v| Action::from_json(v).ok()));
        }
    }
    let restore = std::env::var(app::RESTORE_ENV).ok();
    if restore.is_some() {
        // Safe, as above
        unsafe { std::env::remove_var(app::RESTORE_ENV) };
    }
    let settings = settings::Settings::load();
    let mut quake_toggles = true;

    if !cli.actions.is_empty() && cli.actions.iter().all(|a| a.name == "saveSnippet") {
        // No window needed. Open ones notice the changed file
        return save_snippets(settings, &cli.actions);
    }

    // File managers open a terminal in a folder by starting it there
    if args.is_empty()
        && adopted.is_none()
        && restore.is_none()
        && cli.actions.is_empty()
        && settings.default_profile().starting_directory.as_deref().is_none_or(|d| d == "~")
        && let Some(d) = cwd.filter(|d| d != "/" && *d != settings::expand("~"))
    {
        cli.actions.extend(Action::from_json(&serde_json::json!({ "action": "newTab", "startingDirectory": d })));
    }

    if let Some(s) = cli.summon.take() {
        match s.name.as_deref() {
            Some(quake::NAME) => {
                cli.quake = true;
                quake_toggles = s.toggle;
            }
            n => match summon::run(&s) {
                Ok(true) => return ExitCode::SUCCESS,
                Ok(false) => cli.window = Some(n.unwrap_or("new").into()),
                Err(e) => {
                    eprintln!("sashlight: could not summon the window: {e}");
                    return ExitCode::FAILURE;
                }
            },
        }
    }
    if cli.quake {
        cli.window = Some(quake::NAME.into());
    }
    let mut windows = ipc::windows();
    if cli.window.is_none() {
        // New tabs only go to these when asked for by name
        windows.retain(|w| !w.is_quake() && !w.temporary);
    }
    let spec = cli.window.clone().unwrap_or_else(|| {
        if cli.temporary || settings.globals.windowing_behavior == Windowing::UseNew { "new".into() } else { "0".into() }
    });
    let mut name = String::new();
    match ipc::resolve(&spec, &windows) {
        ipc::Target::Existing(w) => {
            if w.is_quake() {
                return show_quake(&w, &cli, quake_toggles);
            }
            ipc::pass_token(&w, activate::given());
            let actions = if cli.actions.is_empty() { vec![Action::simple("newTab")] } else { cli.actions.clone() };
            match ipc::send(&w, &actions) {
                Ok(()) => return ExitCode::SUCCESS,
                Err(e) => eprintln!("sashlight: window {} didn't answer ({e}), opening a new one", w.id),
            }
        }
        ipc::Target::New(n) => name = n,
    }
    if let Some(e) = cannot_open(name == quake::NAME) {
        eprintln!("sashlight: {e}");
        // Nobody sees that when we were started from a menu
        let _ = std::process::Command::new("notify-send").args(["-a", "Sashlight", "Sashlight can't start", &e]).status();
        return ExitCode::FAILURE;
    }
    #[cfg(target_os = "macos")]
    if !cli.temporary
        && adopted.is_none()
        && let Some(w) = ipc::windows().iter().find(|w| !w.temporary)
        && ipc::open(w, &mac::describe(&args, cwd_given.as_deref(), &cli.actions, &name)).is_ok()
    {
        // That program has all the windows, so that there is one icon in the Dock
        return ExitCode::SUCCESS;
    }
    #[cfg(target_os = "macos")]
    let run = mac::run;
    match run(settings, cli, name, adopted, restore) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sashlight: could not open a window: {e}");
            ExitCode::FAILURE
        }
    }
}

/// All of them, in the points that windows are placed in.
fn monitors(w: &winit::window::Window) -> Vec<egui::Rect> {
    let of = |m: winit::monitor::MonitorHandle| {
        // X11 has the same pixels everywhere, and macOS the same points
        let scale = if cfg!(target_os = "macos") { m.scale_factor() } else { w.scale_factor() };
        let (p, s) = (m.position().to_logical::<f32>(scale), m.size().to_logical::<f32>(scale));
        egui::Rect::from_min_size(egui::pos2(p.x, p.y), egui::vec2(s.width, s.height))
    };
    w.available_monitors().map(of).filter(|r| r.is_positive()).collect()
}

fn on_x11(is_quake: bool) -> bool {
    let set = |k| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    cfg!(target_os = "linux") && set("DISPLAY") && (!set("WAYLAND_DISPLAY") && !set("WAYLAND_SOCKET") || is_quake && quake::through_x11())
}

/// Without these, winit panics or eframe ends without a word.
#[cfg(target_os = "linux")]
fn cannot_open(is_quake: bool) -> Option<String> {
    display::missing(on_x11(is_quake))
}
#[cfg(not(target_os = "linux"))]
fn cannot_open(is_quake: bool) -> Option<String> {
    let _ = is_quake;
    None
}

fn save_snippets(mut s: settings::Settings, actions: &[Action]) -> ExitCode {
    for a in actions {
        if let Err(e) = s.add_snippet(a.str("name").unwrap_or(""), a.str("commandline").unwrap_or(""), a.str("keyChord")) {
            eprintln!("sashlight: {e}");
            return ExitCode::FAILURE;
        }
    }
    println!("Saved to {}", s.path.display());
    ExitCode::SUCCESS
}

/// Show or toggle a quake window that is already running.
fn show_quake(w: &ipc::Window, cli: &cli::Cli, may_hide: bool) -> ExitCode {
    // With something to run, the window should end up visible
    let bare = cli.quake && cli.actions.is_empty();
    let toggle = bare && may_hide;
    ipc::pass_token(w, activate::given());
    let mut r = Ok(());
    if !bare {
        let actions = if cli.actions.is_empty() { vec![Action::simple("newTab")] } else { cli.actions.clone() };
        r = ipc::send(w, &actions).map_err(|e| e.to_string());
    }
    let r = r.and_then(|()| match w.pid() {
        Some(pid) if quake::on_hyprland() => quake::show(if toggle { quake::Show::Toggle } else { quake::Show::On }, pid),
        _ if toggle => ipc::send(w, &[Action::simple("quakeMode")]).map_err(|e| e.to_string()),
        _ if bare => ipc::show(w).map_err(|e| e.to_string()),
        _ => Ok(()),
    });
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sashlight: quake window: {e}");
            ExitCode::FAILURE
        }
    }
}

fn icon_data(svg: &[u8], side: u32) -> Option<egui::IconData> {
    let i = icon::draw_svg(svg, side)?;
    let [width, height] = i.resolution().map(|n| n as u32);
    Some(egui::IconData { rgba: i.pixels().iter().flat_map(|p| p.to_srgba_unmultiplied()).collect(), width, height })
}

/// A tab, and where to confirm that it arrived.
type Adopted = Option<(transfer::Package, Option<std::os::unix::net::UnixStream>)>;

/// Makes the app once its window is there.
type Create = Box<dyn FnOnce(&eframe::CreationContext, Arc<input::Bridge>) -> Result<app::App, Box<dyn std::error::Error + Send + Sync>>>;

/// What a window should look like, and what goes in it.
fn prepare(
    settings: settings::Settings,
    cli: cli::Cli,
    name: String,
    adopted: Adopted,
    restore: Option<String>,
) -> (egui::ViewportBuilder, Create) {
    let g = &settings.globals;
    let mode = g.launch_mode;
    let (cols, rows) = cli.size.unwrap_or((g.initial_cols, g.initial_rows));
    let mut engine = text::Engine::new();
    // The scale isn't known yet, so the first frames may correct this a little
    let profile = settings.default_profile();
    let bar = if g.always_show_tabs || g.show_tabs_in_titlebar { app::TAB_BAR } else { 0.0 };
    let size = (app::grid_size(&mut engine, profile, cols, rows, 1.0) + egui::vec2(0.0, bar)).ceil();
    let mut viewport = egui::ViewportBuilder::default()
        // Rules for windows may look at these before the first frame
        .with_title(cli.actions.first().and_then(|a| a.str("tabTitle")).unwrap_or("Sashlight"))
        .with_app_id(cli.app_id.as_deref().unwrap_or("sashlight"))
        .with_inner_size(size)
        // Its idea of the monitor's size is wrong when that is scaled by a fraction
        .with_clamp_size_to_monitor_size(false)
        .with_min_inner_size([240.0, 120.0])
        .with_transparent(true)
        .with_decorations(!g.show_tabs_in_titlebar)
        .with_maximized(cli.maximized || matches!(mode, LaunchMode::Maximized | LaunchMode::MaximizedFocus))
        .with_fullscreen(cli.fullscreen || mode == LaunchMode::Fullscreen);
    if let Some((x, y)) = cli.pos.as_deref().unwrap_or(&g.initial_position).split_once(',')
        && let (Ok(x), Ok(y)) = (x.trim().parse::<f32>(), y.trim().parse::<f32>())
    {
        viewport = viewport.with_position([x, y]);
    }
    let mut placing = None;
    if let Some(id) = &restore
        && quake::on_hyprland()
        && let Some(at) = state::window(id).and_then(|w| w.place())
    {
        match place::Placing::prepare(id, at) {
            Ok(p) => {
                viewport = viewport.with_title(place::title(id));
                placing = Some(p);
            }
            Err(e) => eprintln!("sashlight: could not open the window where it was: {e}"),
        }
    }
    if g.always_on_top {
        viewport = viewport.with_always_on_top();
    }
    let is_quake = name == quake::NAME;
    if is_quake {
        // Hyprland needs to tell it apart. Elsewhere it should have our icon in the taskbar
        viewport = viewport
            .with_app_id(if quake::on_hyprland() { quake::APP_ID } else { "sashlight" })
            .with_maximized(false)
            .with_fullscreen(false)
            .with_position([0.0, 0.0]);
        if quake::on_hyprland()
            && let Err(e) = quake::prepare()
        {
            eprintln!("sashlight: quake window: {e}");
        }
    }
    // On Wayland it comes from the desktop file
    if on_x11(is_quake)
        && let Some(i) = icon_data(include_bytes!("../assets/sashlight.svg"), 64)
    {
        viewport = viewport.with_icon(i);
    }
    let maximized = viewport.maximized == Some(true) || viewport.fullscreen == Some(true);
    let create = move |cc: &eframe::CreationContext, bridge| {
        let ctx = cc.egui_ctx.clone();
        let server = ipc::Server::start(name, cli.temporary, move || ctx.request_repaint())
            .inspect_err(|e| eprintln!("sashlight: other instances can't reach this window: {e}"))
            .ok();
        let (tab, confirm) = adopted.unzip();
        let origin = tab.map(Origin::Tab).or(restore.map(|id| Origin::Window(id, placing))).unwrap_or(Origin::Nothing);
        // Elsewhere the desktop says that the window is maximized before it gets fitted
        let sized = matches!(origin, Origin::Nothing) && !is_quake && !(cfg!(target_os = "macos") && maximized);
        let mut app = app::App::new(&cc.egui_ctx, engine, settings, bridge, server, cli.actions, cli.focus || is_quake, origin);
        if let Some(w) = cc.winit_window() {
            app.stay_on(&monitors(w));
        }
        // Safe: eframe drops the app before the window
        app.activator = unsafe { activate::Activator::new(cc) };
        #[cfg(target_os = "linux")]
        {
            app.drops = unsafe { drop::Target::new(cc, cc.egui_ctx.clone()) };
        }
        if sized && !app.restored {
            app.fit = Some((size, cols, rows, 8));
        }
        if let Some(mut s) = confirm.flatten() {
            use std::io::Write;
            writeln!(s, "ok")?;
        }
        Ok(app)
    };
    (viewport, Box::new(create))
}

fn options(viewport: egui::ViewportBuilder) -> eframe::NativeOptions {
    let mut o = eframe::NativeOptions { viewport, renderer: eframe::Renderer::Glow, persist_window: false, ..Default::default() };
    // All windows share a thread there, which would wait for the screen after every frame. See `mac::Pace`
    o.glow_options.vsync = !cfg!(target_os = "macos");
    o
}

/// Open a window and stay until it closes.
#[cfg(target_os = "linux")]
fn run(
    settings: settings::Settings,
    cli: cli::Cli,
    name: String,
    adopted: Adopted,
    restore: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let is_quake = name == quake::NAME;
    let (viewport, create) = prepare(settings, cli, name, adopted, restore);
    let bridge = Arc::new(input::Bridge::default());
    let app_bridge = bridge.clone();
    let mut event_loop = winit::event_loop::EventLoop::<eframe::UserEvent>::with_user_event();
    if is_quake && quake::through_x11() {
        use winit::platform::x11::EventLoopBuilderExtX11;
        event_loop.with_x11();
    }
    let event_loop = event_loop.build()?;
    let opened = std::rc::Rc::new(std::cell::Cell::new(false));
    let did = opened.clone();
    let make = move |cc: &eframe::CreationContext| {
        did.set(true);
        Ok(Box::new(create(cc, app_bridge)?) as Box<dyn eframe::App>)
    };
    let inner = eframe::create_native("sashlight", options(viewport), Box::new(make), &event_loop);
    let mut wrapper = input::Wrapper { inner, bridge, mods: Default::default(), alt_types: false };
    event_loop.run_app(&mut wrapper)?;
    // eframe only logs why
    if !opened.get() {
        return Err("OpenGL didn't start. Its driver may be missing: Mesa, on most systems".into());
    }
    Ok(())
}
