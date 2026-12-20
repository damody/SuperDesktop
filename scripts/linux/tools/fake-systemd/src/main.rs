//! Stand-in for the systemd user manager on an isolated session bus, so a
//! headless GNOME Shell can finish setting up its on-demand XWayland display.
//! Every StartUnit/StopUnit job completes immediately with result "done".
use std::sync::atomic::{AtomicU32, Ordering};

use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedObjectPath;

struct Manager {
    next_job: AtomicU32,
}

impl Manager {
    async fn finish(&self, emitter: &SignalEmitter<'_>, unit: &str) -> zbus::fdo::Result<OwnedObjectPath> {
        let id = self.next_job.fetch_add(1, Ordering::Relaxed);
        let path = OwnedObjectPath::try_from(format!("/org/freedesktop/systemd1/job/{id}"))
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?;
        let emitter = emitter.to_owned();
        let job = path.clone();
        eprintln!("fake-systemd: job {id} for {unit}");
        let unit = unit.to_owned();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let _ = zbus::block_on(Manager::job_removed(&emitter, id, job, &unit, "done"));
        });
        Ok(path)
    }
}

#[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
impl Manager {
    async fn subscribe(&self) {}

    async fn start_unit(
        &self,
        name: &str,
        _mode: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        self.finish(&emitter, name).await
    }

    async fn stop_unit(
        &self,
        name: &str,
        _mode: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        self.finish(&emitter, name).await
    }

    #[zbus(signal)]
    async fn job_removed(emitter: &SignalEmitter<'_>, id: u32, job: OwnedObjectPath, unit: &str, result: &str) -> zbus::Result<()>;
}

fn main() -> zbus::Result<()> {
    let _connection = zbus::blocking::connection::Builder::session()?
        .name("org.freedesktop.systemd1")?
        .serve_at("/org/freedesktop/systemd1", Manager { next_job: AtomicU32::new(1) })?
        .build()?;
    loop {
        std::thread::park();
    }
}
