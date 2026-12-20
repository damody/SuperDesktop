// Exports GNOME Shell's window list on the session bus for the SuperDesktop
// taskbar. Mutter implements no foreign-toplevel protocol, so Wayland windows
// are otherwise invisible to other programs; X11 windows also appear here,
// with their X window id, so the taskbar can skip the ones it already sees
// through EWMH.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const BUS_NAME = 'io.github.damody.SuperDesktop.Windows';
const OBJECT_PATH = '/io/github/damody/SuperDesktop/Windows';
const INTERFACE = `<node>
  <interface name="io.github.damody.SuperDesktop.Windows1">
    <property name="Version" type="u" access="read"/>
    <!-- (id, title, wm_class, app_id, pid, x11_window, minimized, focused,
          skip_taskbar, demands_attention, fullscreen, workspace,
          (x, y, width, height)) in most-recently-used order -->
    <method name="List">
      <arg name="windows" type="a(tsssutbbbbbi(iiii))" direction="out"/>
    </method>
    <method name="Activate"><arg name="id" type="t" direction="in"/></method>
    <method name="Minimize"><arg name="id" type="t" direction="in"/></method>
    <method name="Unminimize"><arg name="id" type="t" direction="in"/></method>
    <method name="Maximize"><arg name="id" type="t" direction="in"/></method>
    <method name="Unmaximize"><arg name="id" type="t" direction="in"/></method>
    <method name="Close"><arg name="id" type="t" direction="in"/></method>
    <signal name="Changed"/>
  </interface>
</node>`;

class WindowList {
    constructor() {
        this._tracker = Shell.WindowTracker.get_default();
        this._object = Gio.DBusExportedObject.wrapJSObject(INTERFACE, this);
        this._object.export(Gio.DBus.session, OBJECT_PATH);
        this._nameId = Gio.bus_own_name(Gio.BusType.SESSION, BUS_NAME,
            Gio.BusNameOwnerFlags.NONE, null, null, null);
        this._signals = ['window-created', 'notify::focus-window', 'restacked']
            .map(signal => global.display.connect(signal, () => this._changed()));
    }

    destroy() {
        this._signals.forEach(id => global.display.disconnect(id));
        Gio.bus_unown_name(this._nameId);
        this._object.unexport();
    }

    get Version() {
        return 1;
    }

    _changed() {
        this._object.emit_signal('Changed', null);
    }

    _windows() {
        return global.display.get_tab_list(Meta.TabList.NORMAL_ALL, null);
    }

    _window(id) {
        const window = this._windows().find(candidate => candidate.get_id() === id);
        if (!window)
            throw new GLib.Error(Gio.DBusError, Gio.DBusError.INVALID_ARGS, `no window ${id}`);
        return window;
    }

    List() {
        const focused = global.display.focus_window;
        return this._windows().map(window => {
            const app = this._tracker.get_window_app(window);
            const rect = window.get_frame_rect();
            // An X11 window's description starts with its client window id.
            const x11 = window.get_client_type() === Meta.WindowClientType.X11
                ? Number(/^0x[0-9a-f]+/i.exec(window.get_description() ?? '')?.[0] ?? 0) : 0;
            return [
                window.get_id(),
                window.get_title() ?? '',
                window.get_wm_class() ?? '',
                // Windows without a desktop entry get a "window:N" stand-in app.
                app && !app.is_window_backed() ? app.get_id() : '',
                Math.max(window.get_pid(), 0),
                x11,
                window.minimized,
                window === focused,
                window.skip_taskbar,
                window.demands_attention || window.urgent,
                window.fullscreen,
                window.get_workspace()?.index() ?? -1,
                [rect.x, rect.y, rect.width, rect.height],
            ];
        });
    }

    Activate(id) {
        const window = this._window(id);
        const time = global.get_current_time();
        const workspace = window.get_workspace();
        if (workspace && workspace !== global.workspace_manager.get_active_workspace())
            workspace.activate_with_focus(window, time);
        else
            window.activate(time);
    }

    Minimize(id) {
        this._window(id).minimize();
    }

    Unminimize(id) {
        this._window(id).unminimize();
    }

    Maximize(id) {
        this._window(id).maximize(Meta.MaximizeFlags.BOTH);
    }

    Unmaximize(id) {
        this._window(id).unmaximize(Meta.MaximizeFlags.BOTH);
    }

    Close(id) {
        this._window(id).delete(global.get_current_time());
    }
}

export default class SuperDesktopWindowsExtension extends Extension {
    enable() {
        this._list = new WindowList();
    }

    disable() {
        this._list?.destroy();
        this._list = null;
    }
}
