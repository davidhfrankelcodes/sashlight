//! Stand-ins for what the desktops on Linux need, with the same names as there.

use eframe::egui;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSDictionary, NSNumber, NSUserDefaults, ns_string};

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
    pub fn unhide() {}
}
