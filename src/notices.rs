//! Desktop notifications that lead back to where they came from.

/// Show one. `clicked` gets what lets a window take the focus, where the desktop has such a thing.
#[cfg(target_os = "linux")]
pub fn show(title: &str, body: &str, clicked: impl FnOnce(Option<String>) + Send + 'static) {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    /// Each waits for its click on a thread of its own, and some desktops keep them for days.
    static WAITING: AtomicUsize = AtomicUsize::new(0);
    let (title, body) = (title.to_string(), body.to_string());
    std::thread::spawn(move || {
        let few = WAITING.fetch_add(1, Relaxed) < 16;
        let r = tokio::runtime::Builder::new_current_thread().enable_io().build();
        let shown = few
            && r.is_ok_and(|r| match r.block_on(over_dbus(&title, &body)) {
                Ok(Some(token)) => {
                    clicked(token);
                    true
                }
                Ok(None) => true,
                Err(_) => false,
            });
        WAITING.fetch_sub(1, Relaxed);
        if !shown {
            crate::app::run_detached("notify-send", &["--app-name=Sashlight", "--icon=sashlight", "--", &title, &body]);
        }
    });
}

#[cfg(target_os = "macos")]
pub fn show(title: &str, body: &str, _clicked: impl FnOnce(Option<String>) + Send + 'static) {
    let script = "on run a\ndisplay notification (item 2 of a) with title (item 1 of a)\nend run";
    crate::app::run_detached("osascript", &["-e", script, title, body]);
}

/// Returns once it was clicked, with the token, or is gone. GNOME removes it when we leave the bus.
#[cfg(target_os = "linux")]
async fn over_dbus(title: &str, body: &str) -> zbus::Result<Option<Option<String>>> {
    use std::collections::HashMap;
    use std::future::poll_fn;
    use zbus::export::futures_core::Stream;
    const NAME: &str = "org.freedesktop.Notifications";
    let bus = zbus::Connection::session().await?;
    let server = zbus::Proxy::new(&bus, NAME, "/org/freedesktop/Notifications", NAME).await?;
    // Before it is shown, so that no answer is missed
    let mut signals = Box::pin(server.receive_all_signals().await?);
    let can: Vec<String> = server.call("GetCapabilities", &()).await?;
    let can = |what: &str| can.iter().any(|c| c == what);
    let body = if can("body-markup") { escape(body) } else { body.into() };
    let actions: &[&str] = if can("actions") { &["default", "Show"] } else { &[] };
    let hints: HashMap<&str, zbus::Variant> = [("desktop-entry", "sashlight".into())].into();
    let id: u32 = server.call("Notify", &("Sashlight", 0u32, "sashlight", title, body, actions, hints, -1i32)).await?;
    let mut token = None;
    while let Some(m) = poll_fn(|cx| signals.as_mut().poll_next(cx)).await {
        let (header, b) = (m.header(), m.body());
        match header.member().map(|m| m.as_str()) {
            Some("ActivationToken") => token = b.deserialize::<(u32, String)>().ok().filter(|t| t.0 == id).map(|t| t.1).or(token),
            Some("ActionInvoked") if b.deserialize::<(u32, String)>().is_ok_and(|a| a.0 == id) => return Ok(Some(token)),
            Some("NotificationClosed") if b.deserialize::<(u32, u32)>().is_ok_and(|c| c.0 == id) => return Ok(None),
            _ => {}
        }
    }
    Ok(None)
}

/// What programs say is not markup.
#[cfg(any(target_os = "linux", test))]
fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[test]
fn text_is_not_markup() {
    assert_eq!(escape("<b>a</b> && b"), "&lt;b&gt;a&lt;/b&gt; &amp;&amp; b");
}
