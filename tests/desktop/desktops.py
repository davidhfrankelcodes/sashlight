"""How to start each desktop, see its windows, and use its pointer and keyboard."""

import ast
import glob
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import time

HOME = os.environ["HOME"]
RUNTIME = os.environ["XDG_RUNTIME_DIR"]
OUT = "/out"
WIDTH, HEIGHT = 1600, 1000

# Linux key codes, for a US keyboard
CODES = {c: 2 + i for i, c in enumerate("1234567890-=")}
for first, row in ((16, "qwertyuiop[]"), (30, "asdfghjkl;'`"), (43, "\\zxcvbnm,./")):
    CODES |= {c: first + i for i, c in enumerate(row)}
CODES |= {" ": 57, "\n": 28, "ctrl": 29, "shift": 42, "alt": 56, "esc": 1, "F11": 87}
SHIFTED = dict(zip('!@#$%^&*()_+{}|:"<>?~', "1234567890-=[]\\;',./`"))


def sh(command, **more):
    """The output of a command."""
    r = subprocess.run(command, shell=True, capture_output=True, text=True, timeout=30, **more)
    return r.stdout


def start(command, log):
    """Run something in the background."""
    with open(f"{OUT}/{log}.log", "a") as f:
        return subprocess.Popen(command, shell=True, stdin=subprocess.DEVNULL, stdout=f, stderr=f, start_new_session=True)


def until(f, seconds=10):
    """Wait for something to become true. Returns what `f` returned last."""
    end = time.monotonic() + seconds
    while True:
        r = f()
        if r or time.monotonic() > end:
            return r
        time.sleep(0.1)


def find_xwayland(authority):
    """Quake mode needs it, as Wayland doesn't let windows choose their place."""
    # GNOME has a second one for itself, which leaves other programs waiting
    sockets = until(lambda: sorted(glob.glob("/tmp/.X11-unix/X*")))
    os.environ |= {"DISPLAY": ":" + sockets[0].rsplit("X", 1)[1], "XAUTHORITY": "".join(glob.glob(authority)[:1])}
    # Even a refusal shows that it is there. GNOME only starts it now
    with socket.socket(socket.AF_UNIX) as s:
        s.settimeout(30)
        s.connect(sockets[0])
        s.sendall(struct.pack("<BxHHHHxx", ord("l"), 11, 0, 0, 0))
        began = time.monotonic()
        try:
            answered = s.recv(1)
        except TimeoutError:
            answered = b""
    print(f"Xwayland {'answered' if answered else 'did NOT answer'} after {time.monotonic() - began:.1f} s")


class Desktop:
    env = {}

    def __init__(self):
        os.environ.update(self.env)
        subprocess.run(["dbus-daemon", "--config-file=/tests/system-bus.conf", "--fork", "--nopidfile"], check=True)
        os.environ["DBUS_SYSTEM_BUS_ADDRESS"] = "unix:path=/tmp/system-bus"
        apps, icons = f"{HOME}/.local/share/applications", f"{HOME}/.local/share/icons/hicolor/scalable/apps"
        os.makedirs(apps)
        os.makedirs(icons)
        shutil.copy("/assets/sashlight.desktop", apps)
        shutil.copy("/assets/sashlight.svg", icons)
        self.boot()

    def codes(self, keys):
        """Press keys together, as key codes."""
        steps = [("key", CODES[k], 1) for k in keys]
        return steps + [("key", CODES[k], 0) for k in reversed(keys)]

    def key(self, *keys):
        self.do(self.codes(keys))

    def type(self, text):
        steps = []
        for c in text:
            shift = c in SHIFTED or c.isupper()
            steps += self.codes((["shift"] if shift else []) + [SHIFTED.get(c, c.lower())])
        self.do(steps)

    def move(self, x, y):
        self.do([("move", x, y)])

    def click(self, x, y, times=1):
        self.do([("move", x, y), ("wait", 40)] + [("button", 1), ("button", 0)] * times)

    def drag(self, x, y, x2, y2, hold=0):
        path = [("move", x + (x2 - x) * i / 15, y + (y2 - y) * i / 15) for i in range(1, 16)]
        self.do([("move", x, y), ("wait", 40), ("button", 1), ("wait", 100)] + path + [("wait", hold), ("button", 0)])


class Gnome(Desktop):
    env = {"XDG_SESSION_TYPE": "wayland", "XDG_CURRENT_DESKTOP": "GNOME", "WAYLAND_DISPLAY": "wayland-9"}

    def boot(self):
        shutil.copytree("/tests/gnome-helper", f"{HOME}/.local/share/gnome-shell/extensions/helper@sashlight.test")
        sh("""gsettings set org.gnome.shell enabled-extensions "['helper@sashlight.test']"
            gsettings set org.gnome.shell disable-user-extensions false
            gsettings set org.gnome.shell welcome-dialog-last-shown-version 999
            gsettings set org.gnome.desktop.session idle-delay 0""")
        start(f"gnome-shell --headless --wayland-display wayland-9 --virtual-monitor {WIDTH}x{HEIGHT}", "desktop")

        def ready():
            try:
                return not self.js("return Main.layoutManager._startingUp")
            except RuntimeError:
                return False

        if not until(ready, 60):
            raise RuntimeError("GNOME did not start")
        self.let_go()
        # The shell keeps the pointer until the first click. On a slow computer that is a long one, which opens a menu
        self.click(5, 700)
        self.let_go()
        find_xwayland(f"{RUNTIME}/.mutter-Xwaylandauth*")

    def let_go(self):
        """Close what keeps the keys from windows: that menu, and the overview, which may open late."""
        close = "Main.overview.hide(); Main.layoutManager._bgManagers.forEach(m => m.backgroundActor._backgroundMenu?.close())"

        def free():
            return self.js(f"{close}; return !Main.modalCount && !Main.overview.visible")

        # Twice, as something may be about to open
        if not (until(free) and (time.sleep(0.5) or until(free))):
            raise RuntimeError("GNOME keeps the focus to itself")

    def js(self, code):
        call = ["gdbus", "call", "--session", "--timeout", "60", "-d", "test.Helper", "-o", "/test/Helper", "-m", "test.Helper.Run"]
        r = subprocess.run(call + [json.dumps(code)], capture_output=True, text=True, timeout=70)
        if r.returncode:
            raise RuntimeError(r.stderr)
        answer = json.loads(ast.literal_eval(r.stdout.strip())[0])
        if "error" in answer:
            raise RuntimeError(answer["error"])
        return answer["ok"]

    def do(self, steps):
        lines = {"move": "await T.move({}, {})", "button": "await T.button(1, {})", "key": "await T.key({}, {})", "wait": "await T.sleep({})"}
        self.js("; ".join(lines[s[0]].format(*s[1:]) for s in steps))

    def windows(self):
        return self.js("return T.windows()")

    def activate(self, w):
        self.js(f"T.activate({w['id']})")

    def place(self, w, x, y):
        self.js(f"T.find({w['id']}).move_frame(true, {x}, {y})")

    def click_notification(self, text):
        find = f"""const b = Main.messageTray._banner;
            if (!b || Main.messageTray._notificationState !== 2 || !b.notification.body?.includes({json.dumps(text)})) return null;
            const [x, y] = b.get_transformed_position(); return [x + b.width / 2, y + b.height / 2]"""

        def still():
            # It slides in, and has no place at all until it is drawn
            a = self.js(find)
            time.sleep(0.15)
            return a if a and None not in a and a == self.js(find) else None

        at = until(still)
        if at:
            self.click(*at)
        return bool(at)

    def shot(self, name):
        self.js(f"await T.shot('{OUT}/{name}.png')")

    def copy(self, text):
        subprocess.run(["wl-copy"], input=text, text=True, stdout=subprocess.DEVNULL, timeout=10)
        # It may take the focus for that, for a moment
        time.sleep(1)

    def pasted(self):
        return sh("timeout 5 wl-paste -n")


class FakeInput:
    """KWin's own protocol for made up input, spoken directly so that nothing else is needed."""

    def __init__(self):
        self.s = socket.socket(socket.AF_UNIX)
        self.s.settimeout(10)
        self.s.connect(f"{RUNTIME}/{os.environ['WAYLAND_DISPLAY']}")
        self.last = 2
        self.send(1, 1, struct.pack("=I", 2))  # wl_display.get_registry
        found = {}
        for obj, op, data in self.roundtrip():
            if obj == 2 and op == 0:
                name, size = struct.unpack_from("=II", data)
                found[data[8 : 7 + size].decode()] = (name, struct.unpack_from("=I", data, 8 + (size + 3) // 4 * 4)[0])
        name, version = found["org_kde_kwin_fake_input"]
        self.last += 1
        self.id = self.last
        self.send(2, 0, struct.pack("=I", name) + self.string("org_kde_kwin_fake_input") + struct.pack("=II", min(version, 4), self.id))
        self.send(self.id, 0, self.string("tests") + self.string("tests"))

    def string(self, s):
        b = s.encode() + b"\0"
        return struct.pack("=I", len(b)) + b + b"\0" * (-len(b) % 4)

    def send(self, obj, op, data):
        self.s.sendall(struct.pack("=II", obj, (len(data) + 8) << 16 | op) + data)

    def receive(self, n):
        b = b""
        while len(b) < n:
            more = self.s.recv(n - len(b))
            if not more:
                raise RuntimeError("KWin closed the connection")
            b += more
        return b

    def roundtrip(self):
        self.last += 1
        done = self.last
        self.send(1, 0, struct.pack("=I", done))  # wl_display.sync
        events = []
        while True:
            obj, rest = struct.unpack("=II", self.receive(8))
            data = self.receive((rest >> 16) - 8)
            if obj == 1 and rest & 0xFFFF == 0:
                raise RuntimeError(f"KWin refused: {data}")
            if obj == done:
                return events
            events.append((obj, rest & 0xFFFF, data))

    def do(self, steps):
        for kind, *a in steps:
            if kind == "move":
                self.send(self.id, 9, struct.pack("=ii", *(round(v * 256) for v in a)))
            elif kind == "button":
                self.send(self.id, 2, struct.pack("=II", 0x110, a[0]))
            elif kind == "key":
                self.send(self.id, 10, struct.pack("=II", *a))
            self.roundtrip()
            time.sleep(a[0] / 1000 if kind == "wait" else 0.012 if kind == "key" else 0.03)


class Kde(Desktop):
    env = {
        "XDG_SESSION_TYPE": "wayland",
        "XDG_CURRENT_DESKTOP": "KDE",
        "XDG_MENU_PREFIX": "plasma-",
        "KDE_FULL_SESSION": "true",
        "KDE_SESSION_VERSION": "6",
        "KWIN_WAYLAND_NO_PERMISSION_CHECKS": "1",
        "QT_LOGGING_RULES": "js.debug=true;kwin_scripting.debug=true",
        "QT_FORCE_STDERR_LOGGING": "1",
    }

    def boot(self):
        self.asked = 0
        os.makedirs(f"{HOME}/.config", exist_ok=True)
        with open(f"{HOME}/.config/kscreenlockerrc", "w") as f:
            f.write("[Daemon]\nAutolock=false\nLockOnResume=false\n")
        start(f"kwin_wayland --virtual --no-lockscreen --xwayland --socket wayland-9 --width {WIDTH} --height {HEIGHT}", "desktop")
        if not until(lambda: os.path.exists(f"{RUNTIME}/wayland-9"), 30):
            raise RuntimeError("KWin did not start")
        os.environ |= {"WAYLAND_DISPLAY": "wayland-9", "QT_QPA_PLATFORM": "wayland"}
        time.sleep(1)
        find_xwayland(f"{RUNTIME}/xauth_*")
        sh("dbus-update-activation-environment --all")
        start("plasmashell", "panel")
        if not until(lambda: "org.kde.plasmashell" in sh("qdbus6"), 60):
            raise RuntimeError("Plasma did not start")
        time.sleep(3)
        self.input = until(FakeInput)
        self.do = self.input.do

    def js(self, code):
        """The result of a KWin script, which can only answer through the log."""
        self.asked += 1
        tag = f"answer-{self.asked}"
        with open(f"/tmp/{tag}.js", "w") as f:
            f.write(f"let r; try {{ r = (() => {{ {code} }})() }} catch (e) {{ r = 'error: ' + e }}\nprint('{tag} ' + JSON.stringify(r ?? null))")
        scripting = "qdbus6 org.kde.KWin /Scripting org.kde.kwin.Scripting"
        n = sh(f"{scripting}.loadScript /tmp/{tag}.js {tag}").strip()
        sh(f"qdbus6 org.kde.KWin /Scripting/Script{n} org.kde.kwin.Script.run; {scripting}.unloadScript {tag}")

        def answer():
            with open(f"{OUT}/desktop.log", errors="replace") as f:
                return re.search(tag + " (.*)", f.read())

        m = until(answer, 5)
        if not m or m[1].startswith('"error'):
            raise RuntimeError(f"KWin script: {m and m[1]}")
        return json.loads(m[1])

    def windows(self):
        return self.js("""return workspace.windowList().filter(w => w.normalWindow && w.frameGeometry.width > 0).map(w => {
            const r = w.frameGeometry;
            return {id: String(w.internalId), cls: w.resourceClass, pid: w.pid, x: r.x, y: r.y, w: r.width, h: r.height,
                focus: w.active, min: w.minimized, max: w.maximizeMode === 3, full: w.fullScreen}
        })""")

    def with_window(self, w, code):
        self.js(f"const w = workspace.windowList().find(w => String(w.internalId) === '{w['id']}'); {code}")

    def activate(self, w):
        self.with_window(w, "workspace.activeWindow = w")

    def place(self, w, x, y):
        self.with_window(w, f"const r = w.frameGeometry; w.frameGeometry = {{x: {x}, y: {y}, width: r.width, height: r.height}}")

    def shot(self, name):
        raise RuntimeError("KWin can only take them with a graphics card")

    copy = Gnome.copy
    pasted = Gnome.pasted


class X11(Desktop):
    session = ""
    # Programs that have to be there before it is ready
    parts = ()

    def boot(self):
        os.environ |= {"XDG_SESSION_TYPE": "x11", "DISPLAY": ":7", "XDG_CONFIG_DIRS": "/etc/xdg"}
        shutil.copy("/tests/xorg.conf", "/tmp")
        start("/usr/lib/xorg/Xorg :7 -config /tmp/xorg.conf -logfile /tmp/x.log -noreset -novtswitch -sharevts vt7", "xorg")
        if not until(lambda: "dimensions" in sh("xdpyinfo"), 30):
            raise RuntimeError("X did not start")
        self.prepare()
        sh("dbus-update-activation-environment --all")
        start(self.session, "desktop")
        if not until(lambda: all(sh(f"pgrep -f '{p}'") for p in self.parts), 60):
            raise RuntimeError("the desktop did not start")
        time.sleep(4)

    def prepare(self):
        pass

    def do(self, steps):
        names = {v: k for k, v in CODES.items()} | {29: "Control_L", 42: "Shift_L", 56: "Alt_L", 1: "Escape", 28: "Return", 57: "space"}
        out = []
        for kind, *a in steps:
            if kind == "move":
                out.append(f"mousemove {round(a[0])} {round(a[1])} sleep 0.025")
            elif kind == "button":
                out.append(f"mouse{'down' if a[0] else 'up'} 1 sleep 0.03")
            elif kind == "key":
                # X counts from 8
                out.append(f"key{'down' if a[1] else 'up'} {a[0] + 8} sleep 0.012")
            else:
                out.append(f"sleep {a[0] / 1000}")
        sh("xdotool -", input="\n".join(out))

    def windows(self):
        ids = lambda name: re.findall("0x[0-9a-f]+", sh(f"xprop -root {name}"))
        active = [int(i, 16) for i in ids("_NET_ACTIVE_WINDOW")]
        out = []
        for i in ids("_NET_CLIENT_LIST"):
            props, info = sh(f"xprop -id {i}"), sh(f"xwininfo -id {i}")
            get = lambda name: (re.search(rf"^{name}\([^)]*\) = (.*)$", props, re.M) or ["", ""])[1]
            number = lambda name: int((re.search(rf"{name}:\s*(-?\d+)", info) or [0, 0])[1])
            state = get("_NET_WM_STATE")
            if re.search("DESKTOP|DOCK", get("_NET_WM_WINDOW_TYPE")) or not info:
                continue
            out.append({
                "id": int(i, 16), "cls": (re.findall('"([^"]*)"', get("WM_CLASS")) or [""])[-1], "pid": int(get("_NET_WM_PID") or 0),
                "x": number("Absolute upper-left X"), "y": number("Absolute upper-left Y"), "w": number("Width"), "h": number("Height"),
                "focus": int(i, 16) in active, "min": "HIDDEN" in state, "max": "MAXIMIZED_VERT" in state and "MAXIMIZED_HORZ" in state,
                "full": "FULLSCREEN" in state,
            })  # fmt: skip
        return out

    def activate(self, w):
        sh(f"wmctrl -i -a {w['id']:#x}")

    def place(self, w, x, y):
        sh(f"wmctrl -i -r {w['id']:#x} -e 0,{x},{y},-1,-1")

    def shot(self, name):
        sh(f"import -window root {OUT}/{name}.png")

    def copy(self, text):
        subprocess.run(["xclip", "-selection", "clipboard"], input=text, text=True, stdout=subprocess.DEVNULL, timeout=10)

    def pasted(self):
        return sh("timeout 5 xclip -o -selection clipboard")


class Xfce(X11):
    env = {"XDG_CURRENT_DESKTOP": "XFCE", "DESKTOP_SESSION": "xfce", "XDG_MENU_PREFIX": "xfce-"}
    session, parts = "xfce4-session", ("^xfwm4", "^xfce4-panel", "^xfdesktop")


class Mate(X11):
    env = {"XDG_CURRENT_DESKTOP": "MATE", "DESKTOP_SESSION": "mate", "XDG_MENU_PREFIX": "mate-"}
    session, parts = "mate-session", ("^marco", "mate-panel", "caja")

    def prepare(self):
        sh("gsettings set org.mate.session idle-delay 0")


class Lxqt(X11):
    env = {"XDG_CURRENT_DESKTOP": "LXQt", "DESKTOP_SESSION": "lxqt", "XDG_MENU_PREFIX": "lxqt-", "QT_QPA_PLATFORMTHEME": "lxqt"}
    session, parts = "lxqt-session", ("openbox", "lxqt-panel", "pcmanfm-qt")

    def prepare(self):
        os.makedirs(f"{HOME}/.config/lxqt", exist_ok=True)
        with open(f"{HOME}/.config/lxqt/session.conf", "w") as f:
            f.write("[General]\nwindow_manager=openbox\n")


class Cinnamon(X11):
    env = {"XDG_CURRENT_DESKTOP": "X-Cinnamon", "XDG_SESSION_DESKTOP": "cinnamon", "DESKTOP_SESSION": "cinnamon"}
    session, parts = "cinnamon-session --session cinnamon", ("^cinnamon --replace|^/usr/bin/cinnamon|^cinnamon$",)

    def prepare(self):
        sh("gsettings set org.cinnamon.desktop.session idle-delay 0; gsettings set org.cinnamon.desktop.screensaver lock-enabled false")


ALL = {"gnome": Gnome, "kde": Kde, "xfce": Xfce, "mate": Mate, "lxqt": Lxqt, "cinnamon": Cinnamon}
