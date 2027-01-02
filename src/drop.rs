//! Files, links and text that are dropped on a pane, which types them.
//!
//! winit knows about files on X11 and macOS, but of nothing on Wayland.

use eframe::egui::{self, Pos2};

/// The name of a file, as a shell would want it.
pub fn quote(path: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "/._-+,:@%=".contains(c);
    if !path.is_empty() && path.chars().all(plain) { path.into() } else { format!("'{}'", path.replace('\'', r"'\''")) }
}

/// What to type for a `text/uri-list`: files by their names, and other links as they are.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn from_uris(list: &str, between: &str) -> String {
    let one = |l: &str| match l.strip_prefix("file://") {
        // There may be a host, which is this one
        Some(f) => quote(&decode(&f[f.find('/').unwrap_or(0)..])),
        None => l.to_string(),
    };
    let lines = list.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    lines.map(one).collect::<Vec<_>>().join(between)
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        let hex = |i: usize| b.get(i).and_then(|c| (*c as char).to_digit(16));
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub enum What {
    /// A `text/uri-list`
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Uris(String),
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Text(String),
    Files(Vec<String>),
}

impl What {
    pub fn typed(self, between: &str) -> String {
        match self {
            What::Uris(l) => from_uris(&l, between),
            What::Text(t) => t,
            What::Files(f) => f.iter().map(|f| quote(f)).collect::<Vec<_>>().join(between),
        }
    }
}

/// Files that winit says were dropped, and where. It doesn't say where, so this asks for the pointer.
pub fn from_winit(ctx: &egui::Context) -> Option<(What, Option<Pos2>)> {
    let files = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_string_lossy().into_owned()).collect::<Vec<_>>());
    if files.is_empty() {
        return None;
    }
    let corner = ctx.input(|i| i.viewport().inner_rect).map(|r| r.min);
    Some((What::Files(files), corner.and_then(|c| Some(pointer(ctx)? - c.to_vec2()))))
}

/// Where the pointer is on the desktop, in points.
#[cfg(test)]
fn pointer(_: &egui::Context) -> Option<Pos2> {
    None
}
#[cfg(all(not(test), target_os = "linux"))]
fn pointer(ctx: &egui::Context) -> Option<Pos2> {
    let (x, y) = crate::x11::Desktop::connect().ok()?.pointer()?;
    Some(Pos2::new(x as f32, y as f32) / ctx.pixels_per_point())
}
#[cfg(all(not(test), target_os = "macos"))]
fn pointer(ctx: &egui::Context) -> Option<Pos2> {
    let (x, y) = crate::mac::pointer()?;
    Some(Pos2::new(x, y) / ctx.zoom_factor())
}

#[cfg(target_os = "linux")]
pub use wayland::Target;

#[cfg(target_os = "linux")]
mod wayland {
    use super::What;
    use eframe::egui::{self, Pos2};
    use std::io::{PipeReader, PipeWriter, Read};
    use std::os::fd::{AsFd, AsRawFd};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
    use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
    use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
    use wayland_client::protocol::{wl_registry, wl_seat::WlSeat, wl_surface::WlSurface};
    use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, backend, delegate_noop, event_created_child};
    use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};

    /// The best first. Programs that offer files often offer their names as text, too.
    const TYPES: [&str; 5] = ["text/uri-list", "text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "STRING"];
    /// How long the other program may take to hand over what was dropped, and how much that can be.
    const PATIENCE: Duration = Duration::from_secs(5);
    const MOST: usize = 16 << 20;

    type Dropped = Arc<Mutex<Vec<(What, Pos2)>>>;

    /// Lets things be dropped on a window, until this goes away.
    pub struct Target {
        dropped: Dropped,
        /// Closing it ends the thread
        stop: Option<PipeWriter>,
        thread: Option<JoinHandle<()>>,
    }

    impl Target {
        /// `None` when not on Wayland.
        ///
        /// # Safety
        /// The window has to outlive this.
        pub unsafe fn new(window: &(impl HasWindowHandle + HasDisplayHandle), ctx: egui::Context) -> Option<Self> {
            let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) =
                (window.display_handle().ok()?.as_raw(), window.window_handle().ok()?.as_raw())
            else {
                return None;
            };
            // The compositor only tells the connection that the window belongs to
            let conn = Connection::from_backend(unsafe { backend::Backend::from_foreign_display(d.display.as_ptr().cast()) });
            let id = unsafe { backend::ObjectId::from_ptr(WlSurface::interface(), w.surface.as_ptr().cast()) }.ok()?;
            let surface = WlSurface::from_id(&conn, id).ok()?;
            let (globals, queue) = registry_queue_init::<Listener>(&conn).ok()?;
            let q = queue.handle();
            let manager: WlDataDeviceManager = globals.bind(&q, 1..=3, ()).ok()?;
            let seat: WlSeat = globals.bind(&q, 1..=5, ()).ok()?;
            let device = manager.get_data_device(&seat, &q, ());
            conn.flush().ok()?;
            let (stopped, stop) = std::io::pipe().ok()?;
            let dropped = Dropped::default();
            let l = Listener { surface, device, dropped: dropped.clone(), ctx, over: None, coming: None };
            // winit doesn't wake up for what it doesn't know, so this can't wait for the next frame
            let thread = std::thread::Builder::new().name("drops".into()).spawn(move || listen(conn, queue, l, stopped)).ok()?;
            Some(Target { dropped, stop: Some(stop), thread: Some(thread) })
        }

        /// What was dropped since the last time, and where, in logical pixels.
        pub fn take(&self) -> Vec<(What, Pos2)> {
            std::mem::take(&mut self.dropped.lock().unwrap())
        }
    }

    impl Drop for Target {
        fn drop(&mut self) {
            self.stop = None;
            // It must be done with the connection before that closes
            let _ = self.thread.take().map(JoinHandle::join);
        }
    }

    /// Something that is held over the window.
    struct Over {
        offer: WlDataOffer,
        kind: Option<&'static str>,
        at: Pos2,
        /// The other program and the compositor agreed on what happens to it.
        agreed: bool,
    }

    /// Something that was dropped and is still on its way.
    struct Coming {
        from: PipeReader,
        data: Vec<u8>,
        until: Instant,
        over: Over,
    }

    struct Listener {
        surface: WlSurface,
        device: WlDataDevice,
        dropped: Dropped,
        ctx: egui::Context,
        over: Option<Over>,
        coming: Option<Coming>,
    }

    fn listen(conn: Connection, mut queue: EventQueue<Listener>, mut l: Listener, stop: PipeReader) {
        loop {
            if queue.dispatch_pending(&mut l).is_err() || conn.flush().is_err() {
                break;
            }
            let Some(read) = conn.prepare_read() else { continue };
            let ready = |fd: i32| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // Negative ones are skipped
            let coming = l.coming.as_ref().map_or(-1, |c| c.from.as_raw_fd());
            let mut fds = [ready(read.connection_fd().as_raw_fd()), ready(stop.as_raw_fd()), ready(coming)];
            let wait = l.coming.as_ref().map_or(-1, |c| c.until.saturating_duration_since(Instant::now()).as_millis() as i32 + 1);
            // Safe: these are three valid entries
            unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, wait) };
            if fds[1].revents != 0 {
                break;
            }
            // Even if this woke up for something else, others may have left it to us to read
            if fds[0].revents != 0 {
                match read.read() {
                    Err(backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => break,
                    Ok(_) => {}
                }
            } else {
                drop(read);
            }
            l.receive(fds[2].revents != 0);
        }
        if l.device.version() >= 2 {
            l.device.release();
        }
        let _ = conn.flush();
    }

    impl Listener {
        /// Take in more of what was dropped.
        fn receive(&mut self, ready: bool) {
            let Some(c) = &mut self.coming else { return };
            let mut done = Instant::now() >= c.until;
            let mut whole = false;
            if ready {
                let mut part = [0; 65536];
                match c.from.read(&mut part) {
                    Ok(0) => whole = true,
                    Ok(n) => c.data.extend(&part[..n]),
                    Err(e) => done |= e.kind() != std::io::ErrorKind::Interrupted,
                }
                done |= whole || c.data.len() > MOST;
            }
            if !done {
                return;
            }
            let c = self.coming.take().unwrap();
            if whole {
                // Anything else is an error that ends the program
                if c.over.agreed && c.over.offer.version() >= 3 {
                    c.over.offer.finish();
                }
                let text = String::from_utf8_lossy(&c.data).trim_end_matches('\0').to_string();
                let what = if c.over.kind == Some(TYPES[0]) { What::Uris(text) } else { What::Text(text) };
                self.dropped.lock().unwrap().push((what, c.over.at));
                self.ctx.request_repaint();
            }
            c.over.offer.destroy();
        }

        fn forget(&mut self) {
            if let Some(o) = self.over.take() {
                o.offer.destroy();
            }
        }
    }

    /// The types an offer comes in, which arrive one by one.
    type Kinds = Mutex<Vec<String>>;

    impl Dispatch<WlDataDevice, ()> for Listener {
        fn event(l: &mut Self, _: &WlDataDevice, e: wl_data_device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            use wl_data_device::Event;
            match e {
                Event::Enter { serial, surface, x, y, id } => {
                    l.forget();
                    let Some(offer) = id else { return };
                    let has = offer.data::<Kinds>().map(|k| k.lock().unwrap().clone()).unwrap_or_default();
                    // The frame that winit may draw has surfaces of its own
                    let kind = TYPES.into_iter().find(|t| has.iter().any(|h| h.eq_ignore_ascii_case(t))).filter(|_| surface == l.surface);
                    offer.accept(serial, kind.map(String::from));
                    if offer.version() >= 3 {
                        let action = if kind.is_some() { DndAction::Copy } else { DndAction::None };
                        offer.set_actions(action, action);
                    }
                    l.over = Some(Over { offer, kind, at: Pos2::new(x as f32, y as f32), agreed: false });
                }
                Event::Motion { x, y, .. } => {
                    if let Some(o) = &mut l.over {
                        o.at = Pos2::new(x as f32, y as f32);
                    }
                }
                Event::Drop => {
                    let Some(over) = l.over.take() else { return };
                    let (Some(kind), Ok((from, to))) = (over.kind, std::io::pipe()) else { return over.offer.destroy() };
                    over.offer.receive(kind.into(), to.as_fd());
                    // (Sent before `to` closes, as the library makes a copy of it)
                    if let Some(old) = l.coming.replace(Coming { from, data: vec![], until: Instant::now() + PATIENCE, over }) {
                        old.over.offer.destroy();
                    }
                }
                Event::Leave => l.forget(),
                // What was copied is for `clip`
                Event::Selection { id: Some(offer) } => offer.destroy(),
                _ => {}
            }
        }
        event_created_child!(Listener, WlDataDevice, [
            wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, Kinds::default()),
        ]);
    }

    impl Dispatch<WlDataOffer, Kinds> for Listener {
        fn event(l: &mut Self, o: &WlDataOffer, e: wl_data_offer::Event, kinds: &Kinds, _: &Connection, _: &QueueHandle<Self>) {
            match e {
                wl_data_offer::Event::Offer { mime_type } => kinds.lock().unwrap().push(mime_type),
                wl_data_offer::Event::Action { dnd_action } => {
                    let agreed = matches!(dnd_action, WEnum::Value(a) if a != DndAction::None);
                    // It may still come after the drop
                    for over in l.over.iter_mut().chain(l.coming.iter_mut().map(|c| &mut c.over)).filter(|x| x.offer == *o) {
                        over.agreed = agreed;
                    }
                }
                _ => {}
            }
        }
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Listener {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    delegate_noop!(Listener: ignore WlDataDeviceManager);
    delegate_noop!(Listener: ignore WlSeat);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_quoted_for_a_shell() {
        for (name, want) in [
            ("/home/me/a-b_c.txt", "/home/me/a-b_c.txt"),
            ("/home/me/é.txt", "/home/me/é.txt"),
            ("/a b", "'/a b'"),
            ("/it's", r"'/it'\''s'"),
            ("/$(reboot);`x`", "'/$(reboot);`x`'"),
            ("~", "'~'"),
            ("", "''"),
        ] {
            assert_eq!(quote(name), want);
        }
    }

    #[test]
    fn lists_of_links_become_names() {
        let list = "# from a file manager\r\nfile:///tmp/a%20b.txt\r\nfile://host/tmp/%C3%A9%2525\r\nhttps://example.org/?a=1&b=2\r\n";
        assert_eq!(from_uris(list, " "), "'/tmp/a b.txt' /tmp/é%25 https://example.org/?a=1&b=2");
        assert_eq!(from_uris("file:///a\nfile:///b", "\n"), "/a\n/b");
        // Cut off, or not what it says
        assert_eq!(from_uris("file:///a%2\nfile:///%zz\nfile://x", ","), "/a%2,/%zz,x");
        assert_eq!(from_uris("", " "), "");
    }
}
