//! Whether the desktop is set to light or dark, which winit can't tell on Wayland.

use std::future::poll_fn;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use zbus::export::futures_core::Stream;
use zbus::{Connection, OwnedVariant, Proxy, Variant};

static LIGHT: AtomicBool = AtomicBool::new(false);
const NAMESPACE: &str = "org.freedesktop.appearance";
const KEY: &str = "color-scheme";

pub fn light() -> bool {
    LIGHT.load(Relaxed)
}

/// Keep up with the desktop's setting from now on.
pub fn watch(changed: impl Fn() + Send + 'static) {
    static START: Once = Once::new();
    if cfg!(test) {
        return;
    }
    START.call_once(|| {
        std::thread::spawn(move || {
            if let Ok(r) = tokio::runtime::Builder::new_current_thread().enable_io().build() {
                // Without a portal there is nothing to follow
                let _ = r.block_on(follow(changed));
            }
        });
    });
}

pub fn on_desktop(name: &str) -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|d| d == name))
}

async fn follow(changed: impl Fn()) -> zbus::Result<()> {
    let bus = Connection::session().await?;
    let set = |light: bool| {
        if LIGHT.swap(light, Relaxed) != light {
            changed();
        }
    };
    if on_desktop("XFCE") && follow_xfce(&bus, &set).await.is_ok() {
        return Ok(());
    }
    let set = |v| {
        if let Some(n) = number(v) {
            set(is_light(n, on_desktop("GNOME") || on_desktop("X-Cinnamon")));
        }
    };
    let portal =
        Proxy::new(&bus, "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Settings").await?;
    let mut signals = Box::pin(portal.receive_signal("SettingChanged").await?);
    set(portal.call("Read", &(NAMESPACE, KEY)).await?);
    while let Some(m) = poll_fn(|cx| signals.as_mut().poll_next(cx)).await {
        if let Ok((namespace, key, v)) = m.body().deserialize::<(String, String, OwnedVariant)>()
            && namespace == NAMESPACE
            && key == KEY
        {
            set(v);
        }
    }
    Ok(())
}

/// Xfce doesn't tell the portal. It has light and dark themes, and only their names say which is which.
async fn follow_xfce(bus: &Connection, set: &impl Fn(bool)) -> zbus::Result<()> {
    const CHANNEL: &str = "xsettings";
    const PROPERTY: &str = "/Net/ThemeName";
    let conf = Proxy::new(bus, "org.xfce.Xfconf", "/org/xfce/Xfconf", "org.xfce.Xfconf").await?;
    let mut signals = Box::pin(conf.receive_signal("PropertyChanged").await?);
    let set = |v: OwnedVariant| {
        if let Ok(name) = v.downcast_ref::<&str>() {
            set(is_light_theme(name));
        }
    };
    set(conf.call("GetProperty", &(CHANNEL, PROPERTY)).await?);
    while let Some(m) = poll_fn(|cx| signals.as_mut().poll_next(cx)).await {
        if let Ok((channel, property, v)) = m.body().deserialize::<(String, String, OwnedVariant)>()
            && channel == CHANNEL
            && property == PROPERTY
        {
            set(v);
        }
    }
    Ok(())
}

fn is_light_theme(name: &str) -> bool {
    !name.to_lowercase().contains("dark")
}

/// The portal wraps the answer to `Read` once more than it should.
fn number(v: OwnedVariant) -> Option<u32> {
    match &*v {
        Variant::Variant(inner) => inner.downcast_ref().ok(),
        v => v.downcast_ref().ok(),
    }
}

/// 1 is dark and 2 is light. 0 means no preference, which is what GNOME calls its light style, and
/// programs are light with it in Cinnamon too.
fn is_light(n: u32, light_by_default: bool) -> bool {
    n == 2 || (n == 0 && light_by_default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_setting() {
        let one = |v: Variant| number(v.try_into().unwrap());
        assert_eq!(one(Variant::U32(2)), Some(2));
        assert_eq!(one(Variant::Variant(Box::new(Variant::U32(1)))), Some(1));
        assert_eq!(one(Variant::from("dark")), None);
        assert!(is_light(2, false) && is_light(0, true) && !is_light(0, false) && !is_light(1, true));
        assert!(is_light_theme("Greybird") && !is_light_theme("Adwaita-dark"));
    }
}
