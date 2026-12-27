//! `globalSummon`: a key that brings a window to the front from anywhere, and puts it away again.
//!
//! On Linux the desktop has to bind the key, to `sashlight --summon`. That process does the work where
//! it can: by asking Hyprland, or the window manager on X11. Other Wayland desktops leave windows only
//! the choice to come forward or be minimized, so there the window does it.

use crate::actions::Action;
use crate::ipc::Window;
use serde_json::json;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Desktop {
    /// Go to where the window is.
    Any,
    #[default]
    ToCurrent,
    /// Only look for windows here.
    OnCurrent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Monitor {
    /// Leave the window on its own.
    Any,
    ToCurrent,
    #[default]
    ToMouse,
}

const DESKTOPS: [(&str, Desktop); 3] = [("any", Desktop::Any), ("toCurrent", Desktop::ToCurrent), ("onCurrent", Desktop::OnCurrent)];
const MONITORS: [(&str, Monitor); 3] = [("any", Monitor::Any), ("toCurrent", Monitor::ToCurrent), ("toMouse", Monitor::ToMouse)];

fn pick<T: Copy + Default>(what: &str, options: &[(&str, T); 3], given: Option<&serde_json::Value>) -> Result<T, String> {
    let Some(v) = given.filter(|v| !v.is_null()) else { return Ok(T::default()) };
    options.iter().find(|(n, _)| v == n).map(|(_, t)| *t).ok_or_else(|| {
        let names: Vec<_> = options.iter().map(|(n, _)| format!("\"{n}\"")).collect();
        format!("the {what} to summon a window to is one of {}, not {v}", names.join(", "))
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Summon {
    /// The name or number of a window. Without one it is the last used.
    pub name: Option<String>,
    pub desktop: Desktop,
    pub monitor: Monitor,
    /// Put the window away if it is in front already.
    pub toggle: bool,
    /// How long it takes to slide in from the top, in milliseconds. Only macOS can do that.
    pub slide: u32,
}

impl Summon {
    pub fn from_action(a: &Action) -> Result<Self, String> {
        Ok(Summon {
            name: a.str("name").filter(|n| !["", "0", "last"].contains(n)).map(Into::into),
            desktop: pick("desktop", &DESKTOPS, a.args.get("desktop"))?,
            monitor: pick("monitor", &MONITORS, a.args.get("monitor"))?,
            toggle: a.bool("toggleVisibility") != Some(false),
            // Longer than this is a mistake
            slide: a.f64("dropdownDuration").unwrap_or(0.0).clamp(0.0, 2000.0) as u32,
        })
    }

    /// What `quakeMode` is short for.
    #[cfg(any(target_os = "macos", test))]
    pub fn quake() -> Self {
        let name = Some(crate::quake::NAME.into());
        Summon { name, desktop: Desktop::ToCurrent, monitor: Monitor::ToMouse, toggle: true, slide: 200 }
    }

    pub fn to_action(&self) -> Action {
        let desktop = DESKTOPS.iter().find(|(_, d)| *d == self.desktop).unwrap().0;
        let monitor = MONITORS.iter().find(|(_, m)| *m == self.monitor).unwrap().0;
        let args = json!({ "name": self.name.as_deref().unwrap_or(""), "desktop": desktop, "monitor": monitor, "toggleVisibility": self.toggle, "dropdownDuration": self.slide });
        Action::new("globalSummon", args)
    }

    /// The command line that does the same.
    #[cfg(target_os = "linux")]
    pub fn to_args(&self) -> Vec<String> {
        let a = self.to_action();
        let mut out = vec!["--summon".to_string()];
        for k in ["desktop", "monitor"] {
            out.extend([format!("--{k}"), a.str(k).unwrap().into()]);
        }
        if let Some(n) = &self.name {
            out.extend(["-w".into(), n.clone()]);
        }
        if !self.toggle {
            out.push("--no-toggle".into());
        }
        out
    }

    /// Which of these is meant, of which the last used come first. `None` means to open a new one.
    /// `here` tells whether a window is on the desktop that the user is looking at.
    pub fn choose<'a>(&self, windows: &'a [Window], here: impl Fn(&Window) -> bool) -> Option<&'a Window> {
        match &self.name {
            Some(n) => windows.iter().find(|w| w.name == *n || n.parse() == Ok(w.id)),
            // The quake window has a key of its own
            None => windows.iter().find(|w| !w.temporary && !w.is_quake() && (self.desktop != Desktop::OnCurrent || here(w))),
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::{activate, ipc, on_x11, place, quake, tray, x11};
    use serde_json::Value;

    /// False if there is no such window yet.
    pub fn run(s: &Summon) -> Result<bool, String> {
        let windows = ipc::windows();
        let hyprland = quake::on_hyprland();
        let x = if !hyprland && on_x11(false) { Some(x11::Desktop::connect()?) } else { None };
        let seen = if hyprland && s.name.is_none() && s.desktop == Desktop::OnCurrent {
            on_screen(&place::query("clients").unwrap_or_default(), &place::query("monitors").unwrap_or_default())
        } else {
            vec![]
        };
        let here = |w: &Window| match (&x, w.pid()) {
            (Some(x), Some(pid)) => x.is_here(pid),
            (None, Some(pid)) if hyprland => seen.contains(&pid),
            // Nobody tells, so take it to be
            _ => true,
        };
        let Some(w) = s.choose(&windows, here) else { return Ok(false) };
        let token = activate::given();
        match (w.pid(), x) {
            (Some(pid), _) if hyprland => quake::eval(&script(s, pid))?,
            (Some(pid), Some(x)) => x.summon(s, pid)?,
            _ => {
                ipc::pass_token(w, token);
                ipc::summon(w, s).map_err(|e| e.to_string())?;
            }
        }
        Ok(true)
    }

    /// The processes with a window on a workspace that some monitor shows.
    fn on_screen(clients: &Value, monitors: &Value) -> Vec<u32> {
        let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
        let shown: Vec<Value> = list(monitors).iter().map(|m| m["activeWorkspace"]["name"].clone()).filter(Value::is_string).collect();
        let on = list(clients).into_iter().filter(|c| shown.contains(&c["workspace"]["name"]));
        on.filter_map(|c| c["pid"].as_u64()?.try_into().ok()).collect()
    }

    /// Lua for Hyprland. Each of its monitors shows a workspace of its own, so the current desktop is
    /// whatever is on the monitor in question. Windows can't be minimized there, so they go where the
    /// tray icon also hides them.
    fn script(s: &Summon, pid: u32) -> String {
        let toggle = s.toggle;
        let monitor = match s.monitor {
            Monitor::Any => "nil",
            Monitor::ToCurrent => "hl.get_active_monitor()",
            Monitor::ToMouse => "hl.get_monitor_at_cursor()",
        };
        let stay = if s.desktop == Desktop::Any { "true" } else { "me.workspace.visible" };
        let hidden = tray::WORKSPACE;
        format!(
            r#"
local me, now = nil, hl.get_active_window()
for _, w in ipairs(hl.get_windows()) do
  if w.pid == {pid} then me = w end
end
if not me or not me.workspace then return end
local function move(to) hl.dispatch(hl.dsp.window.move({{ window = "pid:{pid}", workspace = to, follow = false }})) end
local hidden = me.workspace.name == "{hidden}"
if {toggle} and not hidden and now and now.pid == {pid} then
  move("{hidden}")
  return
end
local to = {monitor} or not hidden and me.monitor or hl.get_active_monitor()
local there = me.monitor and to and me.monitor.name == to.name
if to and to.active_workspace and (hidden or not there or not ({stay})) then
  move(to.active_workspace.addressable_name)
end
hl.dispatch(hl.dsp.focus({{ window = "pid:{pid}" }}))
hl.dispatch(hl.dsp.window.bring_to_top())
"#
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn windows_on_a_shown_workspace_are_here() {
            let monitors = json!([{ "activeWorkspace": { "name": "1" } }, { "activeWorkspace": { "name": "web" } }, {}]);
            let on = |pid: u32, name: &str| json!({ "pid": pid, "workspace": { "name": name } });
            let clients = json!([on(5, "1"), on(6, "2"), on(7, "web"), on(8, tray::WORKSPACE), { "pid": 9 }]);
            assert_eq!(on_screen(&clients, &monitors), [5, 7]);
            assert!(on_screen(&Value::Null, &Value::Null).is_empty());
        }

        #[test]
        fn the_same_as_on_the_command_line() {
            for a in [json!({}), json!({ "name": "my work", "desktop": "any", "monitor": "toCurrent", "toggleVisibility": false })] {
                let s = Summon::from_action(&Action::new("globalSummon", a)).unwrap();
                let Ok(crate::cli::Parsed::Run(c)) = crate::cli::parse(&s.to_args(), None) else { panic!() };
                assert_eq!(c.summon, Some(s));
            }
        }
    }
}
#[cfg(target_os = "linux")]
pub use linux::run;

/// The program that has the windows does it. False if there is none.
#[cfg(target_os = "macos")]
pub fn run(s: &Summon) -> Result<bool, String> {
    match crate::ipc::windows().iter().find(|w| !w.temporary) {
        Some(w) => crate::ipc::summon(w, s).map(|()| true).map_err(|e| e.to_string()),
        None => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summon(args: serde_json::Value) -> Result<Summon, String> {
        Summon::from_action(&Action::new("globalSummon", args))
    }

    #[test]
    fn defaults_are_those_of_windows_terminal() {
        let s = summon(json!({})).unwrap();
        assert_eq!(s, Summon { name: None, desktop: Desktop::ToCurrent, monitor: Monitor::ToMouse, toggle: true, slide: 0 });
        assert!(summon(json!({ "desktop": "here" })).unwrap_err().contains("\"onCurrent\""));
        assert!(summon(json!({ "monitor": 1 })).is_err());
        let all = json!({ "name": "a", "desktop": "onCurrent", "monitor": "any", "toggleVisibility": false, "dropdownDuration": 200 });
        let s = summon(all.clone()).unwrap();
        assert_eq!(json!(s.to_action().args), all);
    }

    #[test]
    fn the_window_that_is_meant() {
        let mut busy = Window::example(4, "", "");
        busy.temporary = true;
        let all = [Window::example(3, "_quake", ""), busy, Window::example(2, "", ""), Window::example(1, "work", "")];
        let get = |args, here: &[u64]| summon(args).unwrap().choose(&all, |w| here.contains(&w.id)).map(|w| w.id);
        assert_eq!(get(json!({}), &[]), Some(2));
        assert_eq!(get(json!({ "desktop": "onCurrent" }), &[1]), Some(1));
        assert_eq!(get(json!({ "desktop": "onCurrent" }), &[]), None);
        // By name it is fetched from anywhere
        assert_eq!(get(json!({ "name": "work", "desktop": "onCurrent" }), &[]), Some(1));
        assert_eq!(get(json!({ "name": "2" }), &[]), Some(2));
        assert_eq!(get(json!({ "name": "_quake" }), &[]), Some(3));
        assert_eq!(get(json!({ "name": "play" }), &[]), None);
    }
}
