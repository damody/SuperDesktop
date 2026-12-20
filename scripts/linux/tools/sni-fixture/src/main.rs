//! A StatusNotifierItem for tray smoke tests: a 22px two-colour icon with a
//! title and tooltip, registered with the session's StatusNotifierWatcher.
//! Each Activate / ContextMenu / SecondaryActivate call is appended to the
//! log file given as the first argument.
use std::io::Write;

use zbus::zvariant::{ObjectPath, OwnedObjectPath};

const EDGE: i32 = 22;

struct Item {
    log: std::path::PathBuf,
}

impl Item {
    fn record(&self, event: &str, x: i32, y: i32) {
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&self.log) {
            let _ = writeln!(file, "{event} {x} {y}");
        }
    }
}

/// ARGB32 in network byte order: an orange square with a white centre.
fn pixmap() -> Vec<(i32, i32, Vec<u8>)> {
    let mut data = Vec::with_capacity((EDGE * EDGE * 4) as usize);
    for y in 0..EDGE {
        for x in 0..EDGE {
            let centre = (6..16).contains(&x) && (6..16).contains(&y);
            data.extend_from_slice(if centre { &[255, 255, 255, 255] } else { &[255, 232, 93, 4] });
        }
    }
    vec![(EDGE, EDGE, data)]
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        "superdesktop-sni-fixture"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "SNI Fixture"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        pixmap()
    }
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
        (String::new(), Vec::new(), "SNI Fixture".into(), "Tray smoke test".into())
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        ObjectPath::from_static_str_unchecked("/NO_DBUSMENU").into()
    }
    fn activate(&self, x: i32, y: i32) {
        self.record("activate", x, y);
    }
    fn secondary_activate(&self, x: i32, y: i32) {
        self.record("secondary-activate", x, y);
    }
    fn context_menu(&self, x: i32, y: i32) {
        self.record("context-menu", x, y);
    }
    fn scroll(&self, _delta: i32, _orientation: &str) {}
}

fn main() -> zbus::Result<()> {
    let log = std::env::args_os().nth(1).map(Into::into).unwrap_or_else(|| "sni-fixture.log".into());
    let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
    let connection = zbus::blocking::connection::Builder::session()?
        .name(name.as_str())?
        .serve_at("/StatusNotifierItem", Item { log })?
        .build()?;
    // The watcher may start after the item; keep trying to register.
    loop {
        let registered = connection.call_method(
            Some("org.kde.StatusNotifierWatcher"),
            "/StatusNotifierWatcher",
            Some("org.kde.StatusNotifierWatcher"),
            "RegisterStatusNotifierItem",
            &(name.as_str(),),
        );
        if registered.is_ok() {
            eprintln!("sni-fixture: registered {name}");
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    loop {
        std::thread::park();
    }
}
