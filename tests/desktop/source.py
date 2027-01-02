"""A window to drag two files from."""

import gi

gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gtk  # noqa: E402

FILES = ["file:///tmp/first%20file", "file:///tmp/second"]
# On X11, ones that aren't there can't be dropped
for name in ("/tmp/first file", "/tmp/second"):
    open(name, "w").close()

window = Gtk.Window(title="Drag from here")
window.set_default_size(300, 200)
box = Gtk.EventBox()
box.add(Gtk.Label(label="Files"))
box.drag_source_set(Gdk.ModifierType.BUTTON1_MASK, [], Gdk.DragAction.COPY | Gdk.DragAction.MOVE)
box.drag_source_add_uri_targets()
box.connect("drag-data-get", lambda _, context, data, info, time: data.set_uris(FILES))
box.connect("drag-end", lambda *_: print("drag ended", flush=True))
# It would be a move if the terminal asked for one
box.connect("drag-data-delete", lambda *_: print("DELETE", flush=True))
window.add(box)
window.connect("destroy", Gtk.main_quit)
window.show_all()
Gtk.main()
