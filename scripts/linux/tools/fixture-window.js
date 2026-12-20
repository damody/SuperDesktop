// A plain toplevel window for window-list smoke tests: native Wayland under a
// Wayland session (GDK_BACKEND=x11 makes it an X11 client).
//   gjs -m scripts/linux/tools/fixture-window.js "Title"
import Gtk from 'gi://Gtk?version=4.0';
import {programArgs} from 'system';

const title = programArgs[0] ?? 'Fixture';
const app = new Gtk.Application({flags: 0});
app.connect('activate', () => {
    const window = new Gtk.ApplicationWindow({application: app, title, default_width: 360, default_height: 220});
    window.set_child(new Gtk.Label({label: title}));
    window.present();
});
app.run([]);
