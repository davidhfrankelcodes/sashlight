//! Asking the window manager on X11 to find, place, show and hide windows of other processes.

use crate::summon::{self, Monitor, Summon};
use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, Window};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// Says that the user wants it, which window managers otherwise doubt.
const BY_USER: u32 = 2;
/// The desktop of windows that are on all of them.
const ALL: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    fn has(&self, (x, y): (i32, i32)) -> bool {
        (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
    }
    fn middle(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
    /// Where a window goes when it moves between monitors: the same distance from the corner, if it fits.
    fn carried(&self, from: Rect, to: Rect) -> (i32, i32) {
        let fit = |at: i32, size: i32, start: i32, room: i32| at.min(start + room - size).max(start);
        (fit(self.x - from.x + to.x, self.w, to.x, to.w), fit(self.y - from.y + to.y, self.h, to.y, to.h))
    }
}

pub struct Desktop {
    conn: RustConnection,
    root: Window,
}

type Fallible<T> = Result<T, Box<dyn std::error::Error>>;

impl Desktop {
    pub fn connect() -> Result<Self, String> {
        let (conn, screen) = x11rb::connect(None).map_err(|e| format!("could not reach the X server: {e}"))?;
        let root = conn.setup().roots[screen].root;
        Ok(Desktop { conn, root })
    }

    /// Where the pointer is.
    #[cfg_attr(test, allow(dead_code))]
    pub fn pointer(&self) -> Option<(i32, i32)> {
        let p = self.conn.query_pointer(self.root).ok()?.reply().ok()?;
        Some((p.root_x.into(), p.root_y.into()))
    }

    fn atom(&self, name: &str) -> Fallible<u32> {
        Ok(self.conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
    }

    /// Empty if the window doesn't have it.
    fn numbers(&self, w: Window, property: &str) -> Fallible<Vec<u32>> {
        let r = self.conn.get_property(false, w, self.atom(property)?, AtomEnum::ANY, 0, 100_000)?.reply()?;
        Ok(r.value32().into_iter().flatten().collect())
    }

    fn number(&self, w: Window, property: &str) -> Option<u32> {
        self.numbers(w, property).ok()?.first().copied()
    }

    fn window_of(&self, pid: u32) -> Option<Window> {
        self.numbers(self.root, "_NET_CLIENT_LIST").ok()?.into_iter().find(|w| self.number(*w, "_NET_WM_PID") == Some(pid))
    }

    /// Whether the window of process `pid` is on the current desktop.
    pub fn is_here(&self, pid: u32) -> bool {
        let Some(w) = self.window_of(pid) else { return false };
        let (on, now) = (self.number(w, "_NET_WM_DESKTOP"), self.number(self.root, "_NET_CURRENT_DESKTOP"));
        // Not every window manager has more than one
        on.is_none() || on == Some(ALL) || on == now
    }

    fn ask(&self, w: Window, what: &str, data: [u32; 5]) -> Fallible<()> {
        let m = ClientMessageEvent::new(32, w, self.atom(what)?, data);
        self.conn.send_event(false, self.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, m)?;
        Ok(())
    }

    fn rect(&self, w: Window) -> Fallible<Rect> {
        let g = self.conn.get_geometry(w)?.reply()?;
        let at = self.conn.translate_coordinates(w, self.root, 0, 0)?.reply()?;
        Ok(Rect { x: at.dst_x.into(), y: at.dst_y.into(), w: g.width.into(), h: g.height.into() })
    }

    pub fn summon(&self, s: &Summon, pid: u32) -> Result<(), String> {
        let w = self.window_of(pid).ok_or("the window manager doesn't know that window")?;
        let done = self.bring(s, w).and_then(|()| Ok(self.conn.sync()?));
        done.map_err(|e| format!("the X server refused: {e}"))
    }

    fn bring(&self, s: &Summon, w: Window) -> Fallible<()> {
        let active = self.number(self.root, "_NET_ACTIVE_WINDOW").filter(|a| *a != 0);
        if s.toggle && active == Some(w) {
            const ICONIC: u32 = 3;
            return self.ask(w, "WM_CHANGE_STATE", [ICONIC, 0, 0, 0, 0]);
        }
        if let (Some(now), Some(on)) = (self.number(self.root, "_NET_CURRENT_DESKTOP"), self.number(w, "_NET_WM_DESKTOP"))
            && on != now
            && on != ALL
        {
            match s.desktop {
                // Some window managers would rather fetch the window
                summon::Desktop::Any => self.ask(self.root, "_NET_CURRENT_DESKTOP", [on, 0, 0, 0, 0])?,
                _ => self.ask(w, "_NET_WM_DESKTOP", [now, BY_USER, 0, 0, 0])?,
            }
        }
        // It should come forward even if it can't be moved
        if let Err(e) = self.change_monitor(s, w, active) {
            eprintln!("sashlight: could not move the window to another monitor: {e}");
        }
        self.ask(w, "_NET_ACTIVE_WINDOW", [BY_USER, 0, active.unwrap_or(0), 0, 0])
    }

    fn change_monitor(&self, s: &Summon, w: Window, active: Option<Window>) -> Fallible<()> {
        let at = match s.monitor {
            Monitor::Any => return Ok(()),
            Monitor::ToCurrent => match active {
                Some(a) => self.rect(a)?.middle(),
                None => return Ok(()),
            },
            Monitor::ToMouse => {
                let p = self.conn.query_pointer(self.root)?.reply()?;
                (p.root_x.into(), p.root_y.into())
            }
        };
        let list = self.conn.randr_get_monitors(self.root, true)?.reply()?.monitors;
        let all: Vec<_> = list.iter().map(|m| Rect { x: m.x.into(), y: m.y.into(), w: m.width.into(), h: m.height.into() }).collect();
        let on = |p| all.iter().find(|m| m.has(p)).copied();
        let me = self.rect(w)?;
        let (Some(to), from) = (on(at), on(me.middle())) else { return Ok(()) };
        if from == Some(to) {
            return Ok(());
        }
        let (x, y) = me.carried(from.unwrap_or(to), to);
        // Maximized windows can't be moved, so take that away for a moment
        let states = self.numbers(w, "_NET_WM_STATE")?;
        let [full, vert, horz] = ["_NET_WM_STATE_FULLSCREEN", "_NET_WM_STATE_MAXIMIZED_VERT", "_NET_WM_STATE_MAXIMIZED_HORZ"]
            .map(|n| self.atom(n).ok().filter(|a| states.contains(a)).unwrap_or(0));
        // Both directions together, as some window managers don't take one after the other
        let had = [(full, 0), (vert, horz)];
        let set =
            |on: u32| had.iter().filter(|h| **h != (0, 0)).try_for_each(|(a, b)| self.ask(w, "_NET_WM_STATE", [on, *a, *b, BY_USER, 0]));
        set(0)?;
        // The position is that of the contents, whatever the frame is like
        const STATIC: u32 = 10;
        const X_AND_Y: u32 = 0b11 << 8;
        self.ask(w, "_NET_MOVERESIZE_WINDOW", [STATIC | X_AND_Y | BY_USER << 12, x as u32, y as u32, 0, 0])?;
        set(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_keep_their_place_on_another_monitor() {
        let r = |x, y, w, h| Rect { x, y, w, h };
        let (big, small) = (r(0, 0, 1920, 1080), r(1920, 200, 1280, 720));
        assert_eq!(r(100, 50, 800, 600).carried(big, small), (2020, 250));
        assert_eq!(r(1000, 400, 800, 600).carried(big, small), (2400, 320));
        // Too large: its title bar has to stay in reach
        assert_eq!(r(100, 50, 1700, 900).carried(big, small), (1920, 200));
        assert_eq!(r(2020, 250, 800, 600).carried(small, big), (100, 50));
        assert!(big.has((0, 0)) && !big.has((1920, 5)) && small.has(small.middle()));
    }
}
