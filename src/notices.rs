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

/// Started outside of an app, macOS has no notifications for us, and a script has to do without the clicks.
#[cfg(target_os = "macos")]
pub fn show(title: &str, body: &str, clicked: impl FnOnce(Option<String>) + Send + 'static) {
    if !mac::show(title, body, Box::new(move || clicked(None))) {
        let script = "on run a\ndisplay notification (item 2 of a) with title (item 1 of a)\nend run";
        crate::app::run_detached("osascript", &["-e", script, title, body]);
    }
}

#[cfg(target_os = "macos")]
pub use mac::listen;

#[cfg(target_os = "macos")]
mod mac {
    use block2::{Block, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool, NSObject};
    use objc2::{AnyThread, class, define_class, msg_send};
    use objc2_foundation::NSString;
    use std::cell::OnceCell;
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    #[link(name = "UserNotifications", kind = "framework")]
    unsafe extern "C" {}

    type Clicked = Box<dyn FnOnce() + Send>;

    /// What to do on a click, by number. Many are never clicked.
    static WAITING: Mutex<BTreeMap<u64, Clicked>> = Mutex::new(BTreeMap::new());
    const MOST: usize = 200;

    const ALERT: usize = 1 << 2;
    /// In the list of notifications, and as a banner.
    const LIST_AND_BANNER: usize = 1 << 3 | 1 << 4;

    thread_local! {
        /// The center doesn't keep it alive.
        static LISTENER: OnceCell<Retained<Listener>> = const { OnceCell::new() };
    }

    define_class!(
        // Safe: NSObject asks nothing of its subclasses, and this has no Drop
        #[unsafe(super(NSObject))]
        #[name = "SashlightNotifications"]
        struct Listener;

        impl Listener {
            /// Without this, none are shown while one of our windows is in front.
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(&self, _: &AnyObject, _: &AnyObject, done: &Block<dyn Fn(usize)>) {
                done.call((LIST_AND_BANNER,));
            }
            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn received(&self, _: &AnyObject, response: &AnyObject, done: &Block<dyn Fn()>) {
                // Safe: these are what the methods return
                let id: Retained<NSString> = unsafe {
                    let notification: Retained<AnyObject> = msg_send![response, notification];
                    let request: Retained<AnyObject> = msg_send![&*notification, request];
                    msg_send![&*request, identifier]
                };
                clicked(&id.to_string());
                done.call(());
            }
        }
    );

    /// Notifications stay when we quit, so those of another time must not be taken for ours.
    pub(super) fn name(n: u64) -> String {
        format!("{} {n}", std::process::id())
    }

    pub(super) fn clicked(id: &str) {
        let n = id.split_once(' ').filter(|(p, _)| *p == std::process::id().to_string()).and_then(|(_, n)| n.parse().ok());
        // Not while it is locked: it may show another
        let f = n.and_then(|n: u64| WAITING.lock().unwrap().remove(&n));
        if let Some(f) = f {
            f();
        }
    }

    pub(super) fn wait(f: Clicked) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Relaxed);
        let mut w = WAITING.lock().unwrap();
        w.insert(n, f);
        while w.len() > MOST {
            w.pop_first();
        }
        n
    }

    /// `None` outside of an app, where asking for it would end us.
    fn center() -> Option<Retained<AnyObject>> {
        // Safe: that is what these return
        unsafe {
            let app: Retained<AnyObject> = msg_send![class!(NSBundle), mainBundle];
            let id: Option<Retained<NSString>> = msg_send![&*app, bundleIdentifier];
            id?;
            Some(msg_send![class!(UNUserNotificationCenter), currentNotificationCenter])
        }
    }

    /// Hear of clicks. To be called on the main thread before the app has started, or the click that
    /// started it is lost.
    pub fn listen() {
        let Some(center) = center() else { return };
        // Safe: it has the methods for this, and lives as long as the thread
        unsafe {
            let l: Retained<Listener> = msg_send![Listener::alloc(), init];
            let _: () = msg_send![&*center, setDelegate: &*l];
            // They stay when we quit, but the tabs they lead to are gone
            let _: () = msg_send![&*center, removeAllDeliveredNotifications];
            LISTENER.with(|k| k.set(l).ok());
        }
    }

    /// False if there is no way to.
    pub fn show(title: &str, body: &str, f: Clicked) -> bool {
        if center().is_none() {
            return false;
        }
        let (title, body, id) = (title.to_string(), body.to_string(), name(wait(f)));
        // The first time the user is asked. After that the answer comes at once, on some other thread
        let answered = RcBlock::new(move |yes: Bool, _: *mut AnyObject| {
            let Some(center) = center().filter(|_| yes.as_bool()) else { return };
            let (title, body, id) = (NSString::from_str(&title), NSString::from_str(&body), NSString::from_str(&id));
            // Safe: these take strings, and no trigger means now
            unsafe {
                let content: Retained<AnyObject> = msg_send![class!(UNMutableNotificationContent), new];
                let _: () = msg_send![&*content, setTitle: &*title];
                let _: () = msg_send![&*content, setBody: &*body];
                let none: *const AnyObject = std::ptr::null();
                let request: Retained<AnyObject> =
                    msg_send![class!(UNNotificationRequest), requestWithIdentifier: &*id, content: &*content, trigger: none];
                let done: *const Block<dyn Fn(*mut AnyObject)> = std::ptr::null();
                let _: () = msg_send![&*center, addNotificationRequest: &*request, withCompletionHandler: done];
            }
        });
        // Safe: the block is copied, and holds nothing that is bound to a thread
        if let Some(center) = center() {
            let _: () = unsafe { msg_send![&*center, requestAuthorizationWithOptions: ALERT, completionHandler: &*answered] };
        }
        true
    }

    #[test]
    fn clicks_find_their_way() {
        use std::sync::Arc;
        let seen = Arc::new(Mutex::new(vec![]));
        let show = |what: u64| {
            let seen = seen.clone();
            wait(Box::new(move || seen.lock().unwrap().push(what)))
        };
        let (a, b) = (show(1), show(2));
        clicked(&name(b));
        clicked(&name(b));
        // From before we were started
        clicked(&format!("1 {a}"));
        clicked("something else");
        assert_eq!(*seen.lock().unwrap(), [2]);
        for _ in 0..MOST {
            show(3);
        }
        clicked(&name(a));
        assert_eq!(*seen.lock().unwrap(), [2], "too old");
        // Not in an app here, so nothing is shown and nobody is asked
        assert!(!super::mac::show("a", "b", Box::new(|| {})));
    }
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
