//! What Linux and macOS do differently, for the processes in our terminals.

use alacritty_terminal::event::WindowSize;
use alacritty_terminal::tty::{self, Pty};
use std::io::{Read, Result};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
use std::sync::{Mutex, Once};

pub fn hostname() -> String {
    let mut b = [0u8; 256];
    // Safe: the last byte stays zero
    unsafe { libc::gethostname(b.as_mut_ptr().cast(), b.len() - 1) };
    String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or(&[])).into()
}

pub fn close_on_exec(fd: RawFd) -> Result<()> {
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

/// Make `fd` refer to the file behind `new`, closing what it was.
pub fn replace(fd: RawFd, new: &impl AsRawFd) {
    unsafe { libc::dup2(new.as_raw_fd(), fd) };
    let _ = close_on_exec(fd);
}

#[cfg(target_os = "linux")]
mod os {
    use super::*;

    /// The program's side of its terminal, for as long as we have to keep that open.
    pub struct OtherEnd;

    pub fn start(o: &tty::Options, size: WindowSize) -> Result<(Pty, OtherEnd)> {
        Ok((tty::new(o, size, 0)?, OtherEnd))
    }

    impl OtherEnd {
        pub fn close_when_read(self) {}
    }

    pub fn cwd(pid: i32) -> Option<String> {
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok().map(|p| p.to_string_lossy().into_owned())
    }

    pub fn name(pid: i32) -> Option<String> {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().map(|s| s.trim().to_string())
    }

    /// Something to wait on for the end of a process, which can be sent to another one.
    pub fn watch(pid: i32) -> Result<OwnedFd> {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32;
        if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(unsafe { OwnedFd::from_raw_fd(fd) }) }
    }

    /// Wait for a program that isn't our child.
    pub fn await_exit(pidfd: &OwnedFd, _: i32) -> std::result::Result<i32, i32> {
        let mut p = libc::pollfd { fd: pidfd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        while unsafe { libc::poll(&mut p, 1, -1) } < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {}
        // struct pidfd_info, as of its first version. The status appears once init has reaped the program.
        #[repr(C)]
        #[derive(Default)]
        struct Info {
            mask: u64,
            cgroup: u64,
            ids: [u32; 11],
            exit_code: i32,
        }
        const GET_INFO: u64 = 3 << 30 | (size_of::<Info>() as u64) << 16 | 0xFF << 8 | 11;
        const EXIT: u64 = 1 << 3;
        for _ in 0..20 {
            let mut i = Info { mask: EXIT, ..Default::default() };
            if unsafe { libc::ioctl(pidfd.as_raw_fd(), GET_INFO as _, &mut i) } == 0 && i.mask & EXIT != 0 {
                let c = i.exit_code;
                return if libc::WIFSIGNALED(c) { Err(libc::WTERMSIG(c)) } else { Ok(libc::WEXITSTATUS(c)) };
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // Kernels before 6.15 can't say
        Ok(0)
    }
}

#[cfg(target_os = "macos")]
mod os {
    use super::*;

    /// The program's side of its terminal, for as long as we have to keep that open. When a program
    /// is the last to close it, macOS sometimes throws away what we haven't read yet.
    pub struct OtherEnd(OwnedFd);

    pub fn start(o: &tty::Options, size: WindowSize) -> Result<(Pty, OtherEnd)> {
        let mut ws = libc::winsize {
            ws_row: size.num_lines,
            ws_col: size.num_cols,
            ws_xpixel: size.num_cols.saturating_mul(size.cell_width),
            ws_ypixel: size.num_lines.saturating_mul(size.cell_height),
        };
        let (mut ours, mut theirs) = (0, 0);
        if unsafe { libc::openpty(&mut ours, &mut theirs, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs)) };
        close_on_exec(ours.as_raw_fd())?;
        close_on_exec(theirs.as_raw_fd())?;
        let end = OtherEnd(theirs.try_clone()?);
        Ok((tty::from_fd(o, 0, ours, theirs)?, end))
    }

    impl OtherEnd {
        /// Call this when the program has ended. Reading its output finishes after this.
        pub fn close_when_read(self) {
            for _ in 0..20 {
                let mut left = 0;
                if unsafe { libc::ioctl(self.0.as_raw_fd(), libc::TIOCOUTQ, &mut left) } < 0 || left == 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    pub fn cwd(pid: i32) -> Option<String> {
        let mut i: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = size_of_val(&i) as i32;
        let n = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, (&raw mut i).cast(), size) };
        // Safe: the kernel ends it with a zero
        let path = unsafe { std::ffi::CStr::from_ptr(i.pvi_cdir.vip_path.as_ptr().cast()) };
        (n == size && !path.is_empty()).then(|| path.to_string_lossy().into_owned())
    }

    pub fn name(pid: i32) -> Option<String> {
        let mut b = [0u8; 256];
        let n = unsafe { libc::proc_name(pid, b.as_mut_ptr().cast(), b.len() as u32) };
        (n > 0).then(|| String::from_utf8_lossy(&b[..n as usize]).into())
    }

    /// Linux has a file for a process. Here the pid has to do, and this only takes its place.
    pub fn watch(_: i32) -> Result<OwnedFd> {
        Ok(std::fs::File::open("/dev/null")?.into())
    }

    /// Wait for a program that isn't our child. How it ended is only told to its parent.
    pub fn await_exit(_: &OwnedFd, pid: i32) -> std::result::Result<i32, i32> {
        unsafe {
            let queue = libc::kqueue();
            if queue >= 0 {
                let queue = OwnedFd::from_raw_fd(queue);
                let mut e: libc::kevent = std::mem::zeroed();
                (e.ident, e.filter, e.flags, e.fflags) = (pid as usize, libc::EVFILT_PROC, libc::EV_ADD, libc::NOTE_EXIT);
                let mut out = e;
                // This fails right away if the program is gone
                while libc::kevent(queue.as_raw_fd(), &e, 1, &mut out, 1, std::ptr::null()) < 0
                    && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                {}
            }
        }
        Ok(0)
    }
}

pub use os::*;
static QUIT: AtomicBool = AtomicBool::new(false);
static SIGNALLED: AtomicI32 = AtomicI32::new(-1);
static WINDOWS: Mutex<Vec<eframe::egui::Context>> = Mutex::new(vec![]);

/// Whether the system wants us to end, as when someone logs out.
pub fn told_to_quit() -> bool {
    QUIT.load(Relaxed)
}

/// Ends with the window: on macOS, others may stay open.
pub struct Listening(eframe::egui::Context);

impl Drop for Listening {
    fn drop(&mut self) {
        WINDOWS.lock().unwrap().retain(|c| *c != self.0);
    }
}

/// Have this window look at `told_to_quit` when the time comes, rather than being killed at once.
pub fn quit_on_signals(ctx: &eframe::egui::Context) -> Listening {
    static ONCE: Once = Once::new();
    WINDOWS.lock().unwrap().push(ctx.clone());
    ONCE.call_once(|| {
        let Ok((mut rx, tx)) = std::io::pipe() else { return };
        SIGNALLED.store(tx.into_raw_fd(), Relaxed);
        extern "C" fn note(_: libc::c_int) {
            // Safe: one of the few things that a signal handler may do
            unsafe { libc::write(SIGNALLED.load(Relaxed), b"q".as_ptr().cast(), 1) };
        }
        std::thread::spawn(move || {
            if rx.read_exact(&mut [0]).is_ok() {
                QUIT.store(true, Relaxed);
                WINDOWS.lock().unwrap().iter().for_each(|c| c.request_repaint());
            }
        });
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            // Safe: the structures are plain data, and zeroes mean no flags and an empty mask
            unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                libc::sigaction(s, std::ptr::null(), &mut old);
                // `nohup` asks for some to be ignored
                if old.sa_sigaction == libc::SIG_IGN {
                    continue;
                }
                let mut new: libc::sigaction = std::mem::zeroed();
                new.sa_sigaction = note as extern "C" fn(libc::c_int) as usize;
                // The second one ends us even if we hang
                new.sa_flags = libc::SA_RESTART | libc::SA_RESETHAND;
                libc::sigaction(s, &new, std::ptr::null_mut());
            }
        }
    });
    Listening(ctx.clone())
}
