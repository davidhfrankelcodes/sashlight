//! Finding a screen to open windows on, and saying what is missing when there is none.

use std::ffi::{CString, OsString};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

/// Where WSL has its Wayland socket. It is meant to be linked to from `XDG_RUNTIME_DIR`, but that
/// folder isn't there when systemd didn't start a session.
const WSLG: &str = "/mnt/wslg/runtime-dir";

#[derive(Debug, PartialEq)]
enum Use {
    /// What the environment says.
    AsGiven,
    Wayland(PathBuf),
    X11,
}

fn choose(wayland: Option<OsString>, runtime: Option<OsString>, x11: bool, wslg: &Path, answers: impl Fn(&Path) -> bool) -> Use {
    let Some(name) = wayland.filter(|n| !n.is_empty()) else { return Use::AsGiven };
    // Joining an absolute path gives that path
    if runtime.is_some_and(|d| answers(&Path::new(&d).join(&name))) || Path::new(&name).is_absolute() && answers(Path::new(&name)) {
        return Use::AsGiven;
    }
    let there = wslg.join(&name);
    if answers(&there) {
        Use::Wayland(there)
    } else if x11 {
        Use::X11
    } else {
        Use::AsGiven
    }
}

/// Make the environment name a display that answers, for us and for the programs we start.
///
/// # Safety
/// No other thread may be running yet.
pub unsafe fn settle() {
    let var = |k| std::env::var_os(k);
    if var("WAYLAND_SOCKET").is_some() {
        return;
    }
    let x11 = var("DISPLAY").is_some_and(|d| !d.is_empty());
    match choose(var("WAYLAND_DISPLAY"), var("XDG_RUNTIME_DIR"), x11, Path::new(WSLG), |p| UnixStream::connect(p).is_ok()) {
        Use::AsGiven => {}
        // Safe: the caller promises that we are alone
        Use::Wayland(p) => unsafe { std::env::set_var("WAYLAND_DISPLAY", p) },
        Use::X11 => unsafe { std::env::remove_var("WAYLAND_DISPLAY") },
    }
}

/// A library, and the packages with it on Fedora, Arch, and Debian and Ubuntu.
type Library = (&'static str, [&'static str; 3]);

const EGL: Library = ("libEGL.so.1", ["libglvnd-egl mesa-libEGL mesa-dri-drivers", "libglvnd mesa", "libegl1 libgl1-mesa-dri"]);
const WAYLAND: &[Library] = &[EGL, ("libwayland-egl.so.1", ["libwayland-egl", "wayland", "libwayland-egl1"])];
const X11: &[Library] = &[
    EGL,
    ("libxkbcommon-x11.so.0", ["libxkbcommon-x11", "libxkbcommon-x11", "libxkbcommon-x11-0"]),
    ("libXcursor.so.1", ["libXcursor", "libxcursor", "libxcursor1"]),
    ("libXi.so.6", ["libXi", "libxi", "libxi6"]),
];

fn can_load(name: &str) -> bool {
    let Ok(name) = CString::new(name) else { return false };
    // Safe: a proper string, and these libraries only set themselves up. It stays loaded, as we need it anyway
    unsafe { !libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL).is_null() }
}

/// Which libraries we can't do without are missing, and how to get them.
pub fn missing(x11: bool) -> Option<String> {
    let found = |l: &&Library| can_load(l.0) || x11 && l.0 == EGL.0 && can_load("libGL.so.1");
    let gone: Vec<_> = (if x11 { X11 } else { WAYLAND }).iter().filter(|l| !found(l)).collect();
    let system = ["/usr/bin/dnf", "/usr/bin/pacman", "/usr/bin/apt"].iter().position(|p| Path::new(p).exists());
    (!gone.is_empty()).then(|| describe(&gone, system))
}

fn describe(gone: &[&Library], system: Option<usize>) -> String {
    let names: Vec<_> = gone.iter().map(|l| l.0).collect();
    let what = if gone.len() == 1 { "A library is" } else { "Some libraries are" };
    let mut s = format!("{what} missing: {}.", names.join(", "));
    if let Some(i) = system {
        let packages: Vec<_> = gone.iter().map(|l| l.1[i]).collect();
        s += &format!(" To install: sudo {} {}", ["dnf install", "pacman -S", "apt install"][i], packages.join(" "));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(wayland: &str, runtime: Option<&str>, x11: bool, up: &[&str]) -> Use {
        choose(Some(wayland.into()), runtime.map(Into::into), x11, Path::new("/wslg"), |p| up.iter().any(|u| Path::new(u) == p))
    }

    #[test]
    fn a_display_that_answers_is_kept() {
        assert_eq!(pick("wayland-1", Some("/run/user/1"), true, &["/run/user/1/wayland-1", "/wslg/wayland-1"]), Use::AsGiven);
        assert_eq!(pick("/else/way", Some("/run/user/1"), true, &["/else/way"]), Use::AsGiven);
        assert_eq!(pick("/else/way", None, true, &["/else/way"]), Use::AsGiven);
        // Nothing to go by, so X11 is next anyway
        assert_eq!(choose(None, None, true, Path::new("/wslg"), |_| panic!()), Use::AsGiven);
        assert_eq!(pick("", None, true, &["/wslg"]), Use::AsGiven);
    }

    #[test]
    fn wsl_without_a_session_still_has_a_display() {
        assert_eq!(pick("wayland-0", Some("/run/user/1000"), true, &["/wslg/wayland-0"]), Use::Wayland("/wslg/wayland-0".into()));
        assert_eq!(pick("wayland-0", None, false, &["/wslg/wayland-0"]), Use::Wayland("/wslg/wayland-0".into()));
    }

    #[test]
    fn x11_takes_over_when_wayland_is_gone() {
        assert_eq!(pick("wayland-0", Some("/run/user/1000"), true, &[]), Use::X11);
        // The error should be about what was asked for
        assert_eq!(pick("wayland-0", Some("/run/user/1000"), false, &[]), Use::AsGiven);
    }

    #[test]
    fn missing_libraries_come_with_a_command() {
        assert!(can_load("libc.so.6") && !can_load("libnothing-like-this.so.1"));
        let all: Vec<_> = WAYLAND.iter().collect();
        assert_eq!(
            describe(&all, Some(2)),
            "Some libraries are missing: libEGL.so.1, libwayland-egl.so.1. To install: sudo apt install libegl1 libgl1-mesa-dri libwayland-egl1"
        );
        assert_eq!(describe(&[&X11[2]], None), "A library is missing: libXcursor.so.1.");
    }
}
