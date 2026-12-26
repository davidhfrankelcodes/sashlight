//! Stand-ins for what the desktops on Linux need, with the same names as there.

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
