"""Use Sashlight on a real desktop as a person would. Runs in the container that run.sh starts."""

import json
import os
import shutil
import socket
import struct
import subprocess
import sys
import time
import traceback

from desktops import ALL, OUT, sh, start, until

CONFIG = "/tmp/config"
os.environ |= {"SASHLIGHT_CONFIG_DIR": CONFIG, "HISTFILE": ""}
SHELL = {"profiles": {"list": [{"name": "B", "guid": "{1}", "commandline": "bash --noprofile --norc"}]}}
# From the right edge of a window
CLOSE, MAXIMIZE, MINIMIZE = 23, 69, 115

failed = []
desktop = None


def rect(w):
    return w["x"], w["y"], w["w"], w["h"]


def mine():
    return [w for w in desktop.windows() if w["cls"].startswith("sashlight") and w["w"]]


def steady():
    """Our only window, once it stopped changing."""
    last = None
    for _ in range(40):
        now = mine()
        if len(now) == 1 and now == last:
            return now[0]
        last = now
        time.sleep(0.15)
    raise RuntimeError(f"not one steady window: {last}")


def picture(name):
    """Only for people to look at, so it doesn't matter much if it fails."""
    try:
        desktop.shot(name)
    except Exception as e:
        print("no picture:", e)


def check(what, ok, *about):
    print("ok    " if ok else "FAILED", what, *([] if ok else about))
    if not ok:
        failed.append(what)
        picture(f"failed-{len(failed)}")
        if len(failed) == 1:
            print("       X server:", x_server())
            print(sh("ps -eLo pid,tid,ppid,stat,wchan:24,etimes,args --sort pid; cat /proc/net/unix | grep X11"))


def x_server():
    """How far a program gets with the X server: connected, let in, and served."""
    said, began = [], time.monotonic()
    try:
        with open(os.environ["XAUTHORITY"], "rb") as f:
            cookie = f.read()[-16:]
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(5)
            s.connect(f"/tmp/.X11-unix/X{os.environ['DISPLAY'].split(':')[1].split('.')[0]}")
            said.append("connected")
            s.sendall(struct.pack("<BxHHHHxx", ord("l"), 11, 0, 18, 16) + b"MIT-MAGIC-COOKIE-1\0\0" + cookie)
            head = s.recv(8, socket.MSG_WAITALL)
            s.recv(4 * struct.unpack("<H", head[6:])[0], socket.MSG_WAITALL)
            said.append("let in" if head[0] == 1 else "refused")
            s.sendall(struct.pack("<BxH", 43, 1))  # GetInputFocus
            said.append(f"served ({len(s.recv(32))} bytes)")
    except Exception as e:
        said.append(repr(e))
    return f"{', '.join(said)} after {time.monotonic() - began:.1f} s"


def quit_all(signal="TERM"):
    sh(f"pkill -{signal} -x sashlight")
    if not until(lambda: not sh("pgrep -x sashlight") and not mine()):
        raise RuntimeError("it did not quit")


def fresh(**settings):
    """A window with these settings and no past."""
    quit_all()
    shutil.rmtree(CONFIG, ignore_errors=True)
    os.makedirs(CONFIG)
    with open(f"{CONFIG}/settings.json", "w") as f:
        json.dump(SHELL | settings, f)
    desktop.move(5, 700)
    start("sashlight", "sashlight")
    until(mine)
    return steady()


def answer(command):
    """What a command typed into the window says."""
    sh("rm -f /tmp/answer /tmp/answer.part")
    desktop.type(f"({command}) > /tmp/answer.part; mv /tmp/answer.part /tmp/answer\n")
    return sh("cat /tmp/answer").strip() if until(lambda: os.path.exists("/tmp/answer")) else None


def bar(w, x=700):
    """A place on the title bar without anything on it."""
    return w["x"] + x, w["y"] + 20


def button(w, which):
    desktop.click(w["x"] + w["w"] - which, w["y"] + 16)


def opening():
    fresh()
    # It takes a moment, right after the desktop has started
    w = until(lambda: (m := mine()) and m[0]["focus"] and m[0]) or steady()
    picture("first")
    check("a new window has the focus", w["focus"], w)
    size = answer("stty size")
    check("it has 30 rows and 120 columns", size == "30 120", size, rect(w))


def moving():
    # More than once, as the button can get stuck
    for n in range(1, 4):
        a = steady()
        x, y = bar(a)
        step = 60 if n % 2 else -60
        desktop.drag(x, y, x + step, y + 40)
        b = steady()
        check(f"dragging the title bar moves it, time {n}", 30 <= abs(b["x"] - a["x"]) <= 60 and b["w"] == a["w"], rect(a), rect(b))
    check("it takes typing afterwards", answer("echo typed") == "typed")


def sizes():
    before = steady()
    desktop.click(*bar(before), times=2)
    big = until(lambda: (m := mine()) and m[0]["max"] and m[0])
    check("a double click on the title bar maximizes", big, rect(steady()))
    desktop.click(700, steady()["y"] + 20, times=2)
    until(lambda: not mine()[0]["max"])
    after = steady()
    check("another one restores it", rect(after) == rect(before), rect(before), rect(after))

    button(after, MAXIMIZE)
    check("the maximize button works", until(lambda: mine()[0]["max"]))
    button(steady(), MAXIMIZE)
    until(lambda: not mine()[0]["max"])
    after = steady()
    check("and restores it", rect(after) == rect(before), rect(before), rect(after))

    a = after
    right, bottom = a["x"] + a["w"] - 2, a["y"] + a["h"] - 2
    desktop.drag(right, bottom, right - 60, bottom - 60)
    b = steady()
    check("dragging the corner resizes it", abs(a["w"] - b["w"] - 60) < 12 and abs(a["h"] - b["h"] - 60) < 12, rect(a), rect(b))

    desktop.key("F11")
    check("F11 fills the screen", until(lambda: mine()[0]["full"]), rect(steady()))
    desktop.key("F11")
    until(lambda: not mine()[0]["full"])
    after = steady()
    check("and restores it", rect(after) == rect(b), rect(b), rect(after))


def minimizing():
    button(steady(), MINIMIZE)
    check("the minimize button works", until(lambda: mine()[0]["min"]))
    desktop.activate(mine()[0])
    check("it comes back", until(lambda: not mine()[0]["min"] and mine()[0]["focus"]))
    check("and takes typing", answer("echo back") == "back")


def clipboard():
    desktop.copy("other é✳")
    desktop.type("cat > /tmp/pasted\n")
    desktop.key("ctrl", "shift", "v")
    desktop.type("\n")
    desktop.key("ctrl", "d")
    got = until(lambda: sh("cat /tmp/pasted").strip())
    check("pasting from another program", got == "other é✳", got)
    desktop.type("clear; echo SELECTED\n")
    time.sleep(0.5)
    w = steady()
    desktop.click(w["x"] + 40, w["y"] + 58, times=2)
    desktop.key("ctrl", "shift", "c")
    got = until(lambda: (p := desktop.pasted()) == "SELECTED" and p, 5) or desktop.pasted()
    check("copying for another program", got == "SELECTED", got)


def dropping():
    a = fresh(initialCols=80, initialRows=20)
    desktop.place(a, 20, 60)
    a = steady()
    # Typed in the left pane, and then the right one has the focus
    desktop.type("printf '%s|' ")
    desktop.key("alt", "shift", "=")
    time.sleep(1)
    with open(f"{OUT}/source.log", "w") as f:
        source = subprocess.Popen(["python3", "-u", "/tests/source.py"], stdin=subprocess.DEVNULL, stdout=f, stderr=f)
    try:
        theirs = lambda: next((w for w in desktop.windows() if w["pid"] == source.pid and w["w"]), None)
        desktop.place(until(theirs), 1100, 500)
        time.sleep(1)
        b = theirs()
        x, y = b["x"] + b["w"] / 2, b["y"] + b["h"] / 2
        desktop.drag(x, y, a["x"] + a["w"] * 0.25, a["y"] + a["h"] * 0.6, hold=500)
        time.sleep(1)
        picture("dropped")
        desktop.activate(mine()[0])
        until(lambda: mine()[0]["focus"])
        desktop.type(" > /tmp/dropped\n")
        got = until(lambda: sh("cat /tmp/dropped"), 5)
        check("files dropped on a pane are typed there", got == "/tmp/first file|/tmp/second|", got, rect(a), rect(b))
        said = until(lambda: sh(f"cat {OUT}/source.log"), 5)
        check("and the other program knows that they were copied", "drag ended" in said and "DELETE" not in said, said)
    finally:
        source.kill()
        source.wait()


def tabs():
    a = fresh(initialCols=60, initialRows=14)
    start("sashlight -w new", "sashlight")
    until(lambda: len(mine()) == 2)
    time.sleep(1)
    b = next(w for w in mine() if w["pid"] != a["pid"])
    desktop.place(a, 20, 60)
    desktop.place(b, 800, 500)
    desktop.activate(a)
    until(lambda: any(w["focus"] and w["pid"] == a["pid"] for w in mine()))
    desktop.key("ctrl", "shift", "t")
    time.sleep(1)
    shell = answer("echo $BASHPID; echo $$").split()[-1]
    now = {w["pid"]: w for w in mine()}
    a, b = now[a["pid"]], now[b["pid"]]
    # The second one, which is the current one
    desktop.drag(a["x"] + 300, a["y"] + 24, b["x"] + 380, b["y"] + 20, hold=300)
    check("the focus follows a tab dragged to another window", until(lambda: any(w["focus"] and w["pid"] == b["pid"] for w in mine())), mine())
    check("and its shell is still the same", (got := answer("echo $$")) == shell, shell, got)
    picture("tabs")


def notifications():
    if not hasattr(desktop, "click_notification"):
        return
    a = fresh()
    shell = answer("echo $BASHPID; echo $$").split()[-1]
    said = "UnVuIHRlc3RzPw=="  # Run tests?
    desktop.type(f"sleep 4; printf '\\033]7501;state=blocked:kind=permission:msg={said}\\033\\\\'\n")
    desktop.key("ctrl", "shift", "t")
    start("sashlight -w new", "sashlight")
    until(lambda: any(w["focus"] and w["pid"] != a["pid"] for w in mine()))
    check("a program that needs the user sends a notification", desktop.click_notification("Run tests?"))
    check("clicking it leads to its window", until(lambda: any(w["focus"] and w["pid"] == a["pid"] for w in mine())), mine())
    check("and to its tab", (got := answer("echo $$")) == shell, shell, got)
    picture("notification")


def quake():
    quit_all()
    start("sashlight --quake", "sashlight")
    shown = until(lambda: (m := mine()) and not m[0]["min"] and m[0]["focus"] and m[0])
    check("the quake window opens at the top", shown and shown["y"] < 60 and shown["w"] > 1500, shown)
    time.sleep(1)
    picture("quake")
    start("sashlight --quake", "sashlight")
    check("and hides", until(lambda: not [w for w in mine() if not w["min"]]), mine())
    start("sashlight --quake", "sashlight")
    check("and comes back", until(lambda: [w for w in mine() if not w["min"] and w["focus"]]), mine())


def restoring():
    fresh(firstWindowPreference="persistedWindowLayout", initialCols=70, initialRows=12)
    start("sashlight -w new", "sashlight")
    until(lambda: len(mine()) == 2)
    time.sleep(1.5)
    # As when logging out
    quit_all()
    start("sashlight", "sashlight")
    check("both windows come back", until(lambda: len(mine()) == 2), mine())
    time.sleep(1)
    picture("restored")


def closing():
    button(fresh(), CLOSE)
    check("the close button works", until(lambda: not mine()), mine())


def main():
    global desktop
    began = time.monotonic()
    try:
        desktop = ALL[os.environ["DESKTOP"]]()
    except Exception:
        traceback.print_exc(file=sys.stdout)
        return True
    print(f"started after {time.monotonic() - began:.0f} s")
    for part in (opening, moving, sizes, minimizing, clipboard, dropping, tabs, notifications, quake, restoring, closing):
        try:
            part()
        except Exception:
            traceback.print_exc(file=sys.stdout)
            check(part.__name__, False, "stopped by the error above")
            fresh()
    with open(f"{OUT}/sashlight.log") as f:
        complaints = [line for line in f if not any(k in line for k in ("libEGL", "MESA"))]
    check("nothing to complain about", not complaints, "".join(complaints)[:2000])
    print(f"{len(failed)} failed after {time.monotonic() - began:.0f} s")
    return bool(failed)


sys.exit(main())
