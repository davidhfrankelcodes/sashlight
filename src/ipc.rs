//! Finding and talking to other Sashlight windows, for `-w` and `windowingBehavior`.
//! Each window is a process that owns a socket and a small info file next to it.

use crate::actions::Action;
use crate::summon::Summon;
use crate::transfer::{self, Package};
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn dir() -> PathBuf {
    if let Some(d) = std::env::var_os("SASHLIGHT_CONFIG_DIR") {
        return PathBuf::from(d).join("run");
    }
    // WSL may name one that doesn't exist
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| cfg!(not(target_os = "linux")) || Path::new(d).is_dir()) {
        Some(d) => PathBuf::from(d).join("sashlight"),
        None => crate::settings::state_dir().join("run"),
    }
}

#[derive(Clone, Debug)]
pub struct Window {
    pub id: u64,
    pub name: String,
    /// Of the tab in front.
    pub title: String,
    /// Only there for one command, so nothing else should be opened in it.
    pub temporary: bool,
    focused: u64,
    sock: PathBuf,
}

impl Window {
    /// The process it belongs to.
    pub fn pid(&self) -> Option<u32> {
        self.key()
    }
    /// Tells it apart from other open windows. The same as in its `Server`.
    pub fn key(&self) -> Option<u32> {
        self.sock.file_stem()?.to_str()?.parse().ok()
    }
    pub fn is_quake(&self) -> bool {
        self.name == crate::quake::NAME
    }
    #[cfg(test)]
    pub fn example(id: u64, name: &str, title: &str) -> Self {
        Window { id, name: name.into(), title: title.into(), temporary: false, focused: 0, sock: format!("/x/{}.sock", id + 100).into() }
    }
}

/// Live windows, most recently focused first. Leftovers from crashes are cleaned up.
pub fn windows() -> Vec<Window> {
    windows_in(&dir())
}

fn windows_in(dir: &Path) -> Vec<Window> {
    let mut out = vec![];
    // Not the info files: those are replaced all the time, and a folder may be listed without a file
    // that is being replaced
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let sock = e.path();
        if sock.extension().is_none_or(|x| x != "sock") {
            continue;
        }
        let p = sock.with_extension("json");
        if !p.exists() {
            // It is only just starting, and may not listen yet
            continue;
        }
        if UnixStream::connect(&sock).is_err() {
            let _ = std::fs::remove_file(&p);
            let _ = std::fs::remove_file(&sock);
            continue;
        }
        let Some(v) = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { continue };
        out.push(Window {
            id: v["id"].as_u64().unwrap_or(0),
            name: v["name"].as_str().unwrap_or("").into(),
            title: v["title"].as_str().unwrap_or("").into(),
            temporary: v["temporary"] == true,
            focused: v["focused"].as_u64().unwrap_or(0),
            sock,
        });
    }
    out.sort_by_key(|w| std::cmp::Reverse(w.focused));
    out
}

/// How to call windows in a menu, so that they can be told apart.
pub fn labels(windows: &[Window]) -> Vec<String> {
    let all: Vec<_> = windows.iter().map(label).collect();
    let twins = |l| all.iter().filter(|o| *o == l).count() > 1;
    all.iter().zip(windows).map(|(l, w)| if twins(l) { format!("{l} ({})", w.id) } else { l.clone() }).collect()
}

fn label(w: &Window) -> String {
    let title = if w.title.trim().is_empty() { format!("Window {}", w.id) } else { w.title.replace(char::is_control, " ") };
    let all = match w.name.as_str() {
        "" => title,
        crate::quake::NAME => format!("Quake: {title}"),
        n => format!("{n}: {title}"),
    };
    if all.chars().count() > 60 { all.chars().take(59).chain(['…']).collect() } else { all }
}

pub enum Target {
    Existing(Window),
    /// Open a new window, with this name if one was asked for.
    New(String),
}

/// What `-w <spec>` refers to.
pub fn resolve(spec: &str, windows: &[Window]) -> Target {
    match spec {
        "new" | "-1" => Target::New(String::new()),
        "0" | "last" => windows.first().cloned().map_or(Target::New(String::new()), Target::Existing),
        s => match windows.iter().find(|w| s.parse() == Ok(w.id) || w.name == s) {
            Some(w) => Target::Existing(w.clone()),
            None => Target::New(if s.parse::<i64>().is_ok() { String::new() } else { s.into() }),
        },
    }
}

pub enum Message {
    Run(Vec<Action>),
    /// Come to the front.
    Show,
    /// Come to the front or go away.
    Summon(Summon),
    /// What lets the window that gets it take the focus, for the message after this.
    Token(String),
    /// The window with this key has a tab that was dropped outside it. Is the pointer here?
    Offer(u32),
    /// The window with this key has the pointer, and wants the tab we offered.
    Claim(u32),
    Adopt(Package),
    /// Open another window next to this one, as `mac::describe` says.
    #[cfg(target_os = "macos")]
    Open(Value),
}

/// Give a window the right to come to the front, if we have it.
pub fn pass_token(w: &Window, token: Option<String>) {
    if let Some(t) = token {
        // Older versions don't know this. They answer with an error and stay where they are
        let _ = say(w, &json!({ "token": t }));
    }
}

fn say(w: &Window, v: &Value) -> std::io::Result<()> {
    let mut s = UnixStream::connect(&w.sock)?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    writeln!(s, "{v}")?;
    let ack = transfer::read_line(&mut s)?;
    if ack.trim() == "ok" { Ok(()) } else { Err(std::io::Error::other(ack.trim().to_string())) }
}

pub fn send(w: &Window, actions: &[Action]) -> std::io::Result<()> {
    say(w, &Value::Array(actions.iter().map(Action::to_json).collect()))
}

pub fn show(w: &Window) -> std::io::Result<()> {
    say(w, &json!("show"))
}

pub fn summon(w: &Window, s: &Summon) -> std::io::Result<()> {
    say(w, &json!({ "summon": s.to_action().args }))
}

#[cfg(target_os = "macos")]
pub fn open(w: &Window, what: &Value) -> std::io::Result<()> {
    say(w, &json!({ "open": what }))
}

pub fn offer(w: &Window, from: u32) -> std::io::Result<()> {
    say(w, &json!({ "offer": from }))
}

pub fn claim(w: &Window, from: u32) -> std::io::Result<()> {
    say(w, &json!({ "claim": from }))
}

pub fn give(w: &Window, p: &Package) -> std::io::Result<()> {
    transfer::send(&mut UnixStream::connect(&w.sock)?, p)
}

fn hear(s: &mut UnixStream) -> Result<Option<Message>, String> {
    let line = transfer::read_line(s).map_err(|e| e.to_string())?;
    if line.is_empty() {
        return Ok(None);
    }
    let v: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    if let Some(o) = v.get("open") {
        return Ok(Some(Message::Open(o.clone())));
    }
    let key = |k: &str| v.get(k).and_then(Value::as_u64).map(|p| p as u32);
    if let Some(a) = v.as_array() {
        return a.iter().map(Action::from_json).collect::<Result<_, _>>().map(|a| Some(Message::Run(a)));
    } else if let Some(p) = key("offer") {
        return Ok(Some(Message::Offer(p)));
    } else if let Some(p) = key("claim") {
        return Ok(Some(Message::Claim(p)));
    } else if let Some(t) = v.get("token").and_then(Value::as_str) {
        return Ok(Some(Message::Token(t.into())));
    } else if let Some(s) = v.get("summon") {
        return Summon::from_action(&Action::new("globalSummon", s.clone())).map(|s| Some(Message::Summon(s)));
    } else if v == "show" {
        return Ok(Some(Message::Show));
    } else if v == transfer::hello() {
        return transfer::receive(s).map(|p| Some(Message::Adopt(p))).map_err(|e| e.to_string());
    }
    Err("that window runs a different version of Sashlight".into())
}

/// A process has one window on Linux, and all of them on macOS.
fn new_key() -> u32 {
    if cfg!(target_os = "linux") {
        return std::process::id();
    }
    static COUNT: AtomicU32 = AtomicU32::new(0);
    // Process ids stay below 100000 there
    std::process::id() * 1000 + COUNT.fetch_add(1, Relaxed) % 1000
}

pub struct Server {
    pub id: u64,
    pub key: u32,
    pub name: String,
    pub title: String,
    pub temporary: bool,
    focused: u64,
    base: PathBuf,
    pub inbox: Arc<Mutex<Vec<Message>>>,
}

impl Server {
    pub fn start(name: String, temporary: bool, wake: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        let d = dir();
        std::fs::create_dir_all(&d)?;
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))?;
        // Windows often start together, and mustn't pick the same id
        let lock = std::fs::File::options().write(true).create(true).truncate(false).open(d.join("lock"))?;
        lock.lock()?;
        let taken = windows();
        let id = (1..).find(|i| !taken.iter().any(|w| w.id == *i)).unwrap();
        let key = new_key();
        let base = d.join(key.to_string());
        let sock = base.with_extension("sock");
        let _ = std::fs::remove_file(&sock);
        let l = UnixListener::bind(&sock)?;
        let inbox: Arc<Mutex<Vec<Message>>> = Default::default();
        let queue = inbox.clone();
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = match hear(&mut s) {
                    Ok(None) => continue,
                    Ok(Some(m)) => {
                        let r = writeln!(s, "ok");
                        queue.lock().unwrap().push(m);
                        wake();
                        r
                    }
                    Err(e) => writeln!(s, "{e}"),
                };
            }
        });
        let mut s = Server { id, key, name, title: String::new(), temporary, focused: 0, base, inbox };
        s.announce();
        Ok(s)
    }

    /// Record our name, and that we're the most recently used window.
    pub fn announce(&mut self) {
        self.focused = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        self.write();
    }

    pub fn write(&self) {
        let info = json!({ "id": self.id, "name": self.name, "title": self.title, "temporary": self.temporary, "focused": self.focused })
            .to_string();
        // Others may be reading it, and would take half a file for a window that isn't there
        let new = self.base.with_extension("new");
        let _ = std::fs::write(&new, info).and_then(|()| std::fs::rename(&new, self.base.with_extension("json")));
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.base.with_extension("json"));
        let _ = std::fs::remove_file(self.base.with_extension("sock"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_never_looks_half_there() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = Server {
            id: 1,
            key: 1,
            name: "a name".into(),
            title: String::new(),
            temporary: false,
            focused: 0,
            base: tmp.path().join("1"),
            inbox: Default::default(),
        };
        s.announce();
        let file = s.base.with_extension("json");
        std::thread::scope(|t| {
            let writer = t.spawn(|| (0..3000).for_each(|_| s.announce()));
            while !writer.is_finished() {
                let text = std::fs::read_to_string(&file).unwrap();
                assert!(serde_json::from_str::<Value>(&text).is_ok(), "read {text:?}");
            }
        });
    }

    #[test]
    fn busy_windows_are_always_found() {
        let tmp = tempfile::tempdir().unwrap();
        let _socks: Vec<_> = (1..=8).map(|i| UnixListener::bind(tmp.path().join(format!("{i}.sock"))).unwrap()).collect();
        let server = |i: u64| Server {
            id: i,
            key: i as u32,
            name: String::new(),
            title: String::new(),
            temporary: false,
            focused: 0,
            base: tmp.path().join(i.to_string()),
            inbox: Default::default(),
        };
        let done = AtomicU32::new(0);
        let mut all: Vec<_> = (1..=8).map(server).collect();
        all.iter_mut().for_each(Server::announce);
        std::thread::scope(|t| {
            for s in &mut all {
                let done = &done;
                t.spawn(move || {
                    while done.load(Relaxed) == 0 {
                        s.announce()
                    }
                });
            }
            let missed = (0..60).filter(|_| windows_in(tmp.path()).len() != 8).count();
            done.store(1, Relaxed);
            assert_eq!(missed, 0);
        });
    }

    #[test]
    fn windows_have_readable_labels() {
        let l = |name: &str, title: &str| label(&Window::example(3, name, title));
        assert_eq!(l("", "~/src"), "~/src");
        assert_eq!(l("", " "), "Window 3");
        assert_eq!(l("work", "vim"), "work: vim");
        assert_eq!(l("_quake", "my_file"), "Quake: my_file");
        assert_eq!(l("", "a\nb"), "a b");
        assert_eq!(l("", "✳ Claude Code"), "✳ Claude Code");
        assert_eq!(l("", &"é".repeat(80)).chars().count(), 60);
        let all = [Window::example(1, "", "Bash"), Window::example(2, "", "vim"), Window::example(3, "", "Bash")];
        assert_eq!(labels(&all), ["Bash (1)", "vim", "Bash (3)"]);
    }

    #[test]
    fn windows_are_found_by_number_and_name() {
        let w = |id, name: &str| Window::example(id, name, "");
        let all = [w(2, "work"), w(1, "")];
        let got = |s: &str| match resolve(s, &all) {
            Target::Existing(w) => format!("{}", w.id),
            Target::New(n) => format!("new {n}"),
        };
        for (spec, want) in
            [("0", "2"), ("last", "2"), ("1", "1"), ("work", "2"), ("new", "new "), ("-1", "new "), ("7", "new "), ("play", "new play")]
        {
            assert_eq!(got(spec), want, "{spec}");
        }
        assert_eq!(all[0].key(), Some(102));
    }
}
