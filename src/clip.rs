//! Clipboard access. Tests use an in-memory one so they never touch the real desktop clipboard.

use eframe::egui;
#[cfg(test)]
use std::cell::RefCell;

#[cfg(all(not(test), target_os = "linux"))]
type Job = Box<dyn FnOnce(&mut Option<arboard::Clipboard>) + Send>;

/// Do something with the clipboard, on a thread of its own: it asks other programs and maybe an X server, and
/// the window must not hang along with one that doesn't answer. `None` if it takes too long.
#[cfg(all(not(test), target_os = "linux"))]
fn with<R: Send + 'static>(f: impl FnOnce(&mut Option<arboard::Clipboard>) -> R + Send + 'static) -> Option<R> {
    use std::sync::{LazyLock, mpsc};
    static JOBS: LazyLock<mpsc::Sender<Job>> = LazyLock::new(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            let mut c = arboard::Clipboard::new().ok();
            rx.iter().for_each(|job| job(&mut c));
        });
        tx
    });
    let (tx, rx) = mpsc::sync_channel(1);
    let _ = JOBS.send(Box::new(move |c| {
        let _ = tx.send(f(c));
    }));
    rx.recv_timeout(std::time::Duration::from_secs(2)).ok()
}
#[cfg(all(not(test), not(target_os = "linux")))]
fn with<R>(f: impl FnOnce(&mut Option<arboard::Clipboard>) -> R) -> Option<R> {
    thread_local!(static CLIP: std::cell::RefCell<Option<arboard::Clipboard>> = std::cell::RefCell::new(arboard::Clipboard::new().ok()));
    CLIP.with(|c| Some(f(&mut c.borrow_mut())))
}
#[cfg(test)]
thread_local!(static CLIP: RefCell<String> = const { RefCell::new(String::new()) });

#[cfg(test)]
pub fn set(_: &egui::Context, text: String, _html: Option<String>) {
    CLIP.with(|c| *c.borrow_mut() = text);
}
#[cfg(test)]
pub fn get(_: &egui::Context) -> Option<String> {
    CLIP.with(|c| Some(c.borrow().clone()))
}
#[cfg(any(test, not(target_os = "linux")))]
pub fn set_primary(_: String) {}
#[cfg(any(test, not(target_os = "linux")))]
pub fn get_primary() -> Option<String> {
    None
}

#[cfg(not(test))]
pub fn set(ctx: &egui::Context, text: String, html: Option<String>) {
    let copy = text.clone();
    let ok = with(move |c| {
        c.as_mut().is_some_and(|c| match html {
            Some(h) => c.set_html(h, Some(copy)).is_ok(),
            None => c.set_text(copy).is_ok(),
        })
    });
    if ok == Some(false) {
        ctx.copy_text(text);
    }
}

/// `None` means the text will arrive later as an egui paste event.
#[cfg(not(test))]
pub fn get(ctx: &egui::Context) -> Option<String> {
    // Without an answer there is nothing to paste
    let r = with(|c| c.as_mut().map(|c| c.get_text().unwrap_or_default())).unwrap_or(Some(String::new()));
    if r.is_none() {
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
    }
    r
}

#[cfg(all(not(test), target_os = "linux"))]
pub fn set_primary(text: String) {
    use arboard::{LinuxClipboardKind, SetExtLinux};
    with(|c| {
        if let Some(c) = c {
            let _ = c.set().clipboard(LinuxClipboardKind::Primary).text(text);
        }
    });
}

#[cfg(all(not(test), target_os = "linux"))]
pub fn get_primary() -> Option<String> {
    use arboard::{GetExtLinux, LinuxClipboardKind};
    with(|c| c.as_mut()?.get().clipboard(LinuxClipboardKind::Primary).text().ok())?
}
