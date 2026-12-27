// Runs the code it is sent over D-Bus inside GNOME Shell. Only for the containers of the tests
import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Shell from 'gi://Shell';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const INTERFACE = `<node><interface name="test.Helper"><method name="Run">
    <arg type="s" direction="in"/><arg type="s" direction="out"/></method></interface></node>`;
const AsyncFunction = (async () => {}).constructor;
const sleep = ms => new Promise(done => GLib.timeout_add(0, ms, () => (done(), false)));
const now = () => GLib.get_monotonic_time();
const windows = () => global.get_window_actors().map(a => a.meta_window);
let pointer, keyboard;

const T = {
    sleep,
    windows: () => windows().map(w => {
        const r = w.get_frame_rect();
        const max = w.is_maximized ? w.is_maximized() : w.get_maximized() === 3;
        return {id: w.get_id(), cls: w.get_wm_class() ?? '', pid: w.get_pid(), x: r.x, y: r.y, w: r.width, h: r.height,
            focus: w.has_focus(), min: w.minimized, max, full: w.is_fullscreen()};
    }),
    find: id => windows().find(w => w.get_id() === id),
    activate: id => T.find(id).activate(now() / 1000),
    async move(x, y) {
        pointer.notify_absolute_motion(now(), x, y);
        await sleep(25);
    },
    async button(b, down) {
        pointer.notify_button(now(), b, down ? 1 : 0);
        await sleep(30);
    },
    async key(code, down) {
        keyboard.notify_key(now(), code, down ? 1 : 0);
        await sleep(12);
    },
    shot(path) {
        const stream = Gio.File.new_for_path(path).replace(null, false, 0, null);
        const s = new Shell.Screenshot();
        return new Promise(done => s.screenshot(true, stream, (_, r) => {
            s.screenshot_finish(r);
            stream.close(null);
            done();
        }));
    },
};

export default class extends Extension {
    enable() {
        const seat = global.stage.get_context().get_backend().get_default_seat();
        pointer = seat.create_virtual_device(Clutter.InputDeviceType.POINTER_DEVICE);
        keyboard = seat.create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE);
        this.exported = Gio.DBusExportedObject.wrapJSObject(INTERFACE, {
            RunAsync: async ([code], call) => {
                let answer;
                try {
                    answer = {ok: await new AsyncFunction('T', 'Main', code)(T, Main) ?? null};
                } catch (e) {
                    answer = {error: `${e}\n${e.stack}`};
                }
                call.return_value(new GLib.Variant('(s)', [JSON.stringify(answer)]));
            },
        });
        this.exported.export(Gio.DBus.session, '/test/Helper');
        Gio.DBus.session.own_name('test.Helper', 0, null, null);
    }

    disable() {
        this.exported.unexport();
    }
}
