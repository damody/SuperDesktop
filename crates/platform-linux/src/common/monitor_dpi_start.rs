//! Linux counterpart of `platform-win::common::monitor_dpi_start`: monitor
//! topology from RandR and the X11 scale factor.

use crate::x11;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorRecord {
    pub device_name: String,
    pub primary: bool,
    pub bounds: ScreenRect,
    pub work_area: ScreenRect,
    pub dpi_x: u32,
    pub dpi_y: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotOrigin {
    RealProfile,
    VirtualFixture,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorSnapshot {
    pub origin: SnapshotOrigin,
    pub monitors: Vec<MonitorRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TopologyEvent {
    Added {
        device_name: String,
    },
    Removed {
        device_name: String,
    },
    PrimaryChanged {
        device_name: String,
    },
    DpiChanged {
        device_name: String,
        dpi_x: u32,
        dpi_y: u32,
    },
}

/// Pure, explicitly virtual adapter used only for topology-event coverage.
pub struct VirtualTopologyAdapter {
    monitors: Vec<MonitorRecord>,
}
impl VirtualTopologyAdapter {
    pub fn new(monitors: Vec<MonitorRecord>) -> Result<Self, &'static str> {
        validate(&monitors)?;
        Ok(Self { monitors })
    }
    pub fn snapshot(&self) -> MonitorSnapshot {
        MonitorSnapshot {
            origin: SnapshotOrigin::VirtualFixture,
            monitors: self.monitors.clone(),
        }
    }
    pub fn add(&mut self, monitor: MonitorRecord) -> Result<TopologyEvent, &'static str> {
        if self
            .monitors
            .iter()
            .any(|m| m.device_name == monitor.device_name)
        {
            return Err("virtual-monitor-duplicate");
        };
        self.monitors.push(monitor.clone());
        validate(&self.monitors)?;
        Ok(TopologyEvent::Added {
            device_name: monitor.device_name,
        })
    }
    pub fn remove(&mut self, device_name: &str) -> Result<TopologyEvent, &'static str> {
        let index = self
            .monitors
            .iter()
            .position(|m| m.device_name == device_name)
            .ok_or("virtual-monitor-missing")?;
        if self.monitors[index].primary {
            return Err("virtual-primary-remove-refused");
        };
        self.monitors.remove(index);
        Ok(TopologyEvent::Removed {
            device_name: device_name.to_owned(),
        })
    }
    pub fn set_primary(&mut self, device_name: &str) -> Result<TopologyEvent, &'static str> {
        let index = self
            .monitors
            .iter()
            .position(|m| m.device_name == device_name)
            .ok_or("virtual-monitor-missing")?;
        for monitor in &mut self.monitors {
            monitor.primary = false;
        }
        self.monitors[index].primary = true;
        Ok(TopologyEvent::PrimaryChanged {
            device_name: device_name.to_owned(),
        })
    }
    pub fn set_dpi(
        &mut self,
        device_name: &str,
        dpi_x: u32,
        dpi_y: u32,
    ) -> Result<TopologyEvent, &'static str> {
        if dpi_x == 0 || dpi_y == 0 {
            return Err("virtual-dpi-zero");
        };
        let monitor = self
            .monitors
            .iter_mut()
            .find(|m| m.device_name == device_name)
            .ok_or("virtual-monitor-missing")?;
        monitor.dpi_x = dpi_x;
        monitor.dpi_y = dpi_y;
        Ok(TopologyEvent::DpiChanged {
            device_name: device_name.to_owned(),
            dpi_x,
            dpi_y,
        })
    }
}

fn validate(monitors: &[MonitorRecord]) -> Result<(), &'static str> {
    if monitors.is_empty() {
        return Err("monitor-set-empty");
    };
    if monitors.iter().filter(|m| m.primary).count() != 1 {
        return Err("monitor-set-primary-invalid");
    };
    if monitors.iter().any(|m| {
        m.device_name.is_empty()
            || m.dpi_x == 0
            || m.dpi_y == 0
            || m.bounds.right <= m.bounds.left
            || m.bounds.bottom <= m.bounds.top
    }) {
        return Err("monitor-set-invalid");
    };
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartHostProbe {
    Available {
        taskbar_class: String,
        host_class: String,
        host_pid: u32,
        host_executable: String,
        input_events_sent: u32,
        escape_events_sent: u32,
        foreground_changed: bool,
        restored: bool,
    },
    Unavailable {
        reason: &'static str,
        observed_taskbar_class: Option<String>,
    },
}

/// Converts a read-only taskbar-class observation into the only permitted Start
/// capability result for this change.  Keeping this pure makes the missing-host
/// and untrusted-host dispositions testable without touching the shell.
pub fn start_probe_from_observation(observed_taskbar_class: Option<String>) -> StartHostProbe {
    match observed_taskbar_class {
        Some(observed_taskbar_class) => StartHostProbe::Unavailable {
            reason: "untrusted-start-host-invocation-refused",
            observed_taskbar_class: Some(observed_taskbar_class),
        },
        None => StartHostProbe::Unavailable {
            reason: "taskbar-host-not-found",
            observed_taskbar_class: None,
        },
    }
}

/// Per-monitor DPI awareness is implicit on X11 (coordinates are physical).
pub fn enable_per_monitor_v2() -> Result<(), &'static str> {
    Ok(())
}

/// RandR monitors with the GPUI scale expressed as DPI (96 × scale) and the
/// EWMH work area clipped to each monitor.
pub fn snapshot_real_monitors() -> Result<MonitorSnapshot, &'static str> {
    let connection = x11::connection().map_err(|_| "monitor-display-unavailable")?;
    let monitors = connection.monitors().map_err(|_| "monitor-enumeration")?;
    let dpi = scale_dpi(connection);
    let work_area = connection.work_area();
    let mut records = monitors
        .into_iter()
        .map(|monitor| {
            let bounds = rect(monitor.bounds);
            let work = work_area
                .map(rect)
                .and_then(|work| intersect(&bounds, &work))
                .unwrap_or_else(|| bounds.clone());
            MonitorRecord {
                device_name: monitor.name,
                primary: monitor.primary,
                bounds,
                work_area: work,
                dpi_x: dpi,
                dpi_y: dpi,
            }
        })
        .collect::<Vec<_>>();
    if records.is_empty() {
        return Err("monitor-none");
    }
    if !records.iter().any(|monitor| monitor.primary) {
        records[0].primary = true;
    }
    validate(&records)?;
    Ok(MonitorSnapshot {
        origin: SnapshotOrigin::RealProfile,
        monitors: records,
    })
}

fn rect(value: x11::Rect) -> ScreenRect {
    ScreenRect {
        left: value.x,
        top: value.y,
        right: value.x + value.width,
        bottom: value.y + value.height,
    }
}

fn intersect(left: &ScreenRect, right: &ScreenRect) -> Option<ScreenRect> {
    let result = ScreenRect {
        left: left.left.max(right.left),
        top: left.top.max(right.top),
        right: left.right.min(right.right),
        bottom: left.bottom.min(right.bottom),
    };
    (result.right > result.left && result.bottom > result.top).then_some(result)
}

/// Same precedence as GPUI's X11 backend: `GDK_SCALE`, then `Xft.dpi`.
fn scale_dpi(connection: &x11::X11) -> u32 {
    if let Some(scale) = std::env::var("GDK_SCALE")
        .ok()
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|scale| *scale >= 1.0)
    {
        return (96.0 * scale).round() as u32;
    }
    connection
        .string_property(connection.root, "RESOURCE_MANAGER")
        .and_then(|resources| xft_dpi(&resources))
        .unwrap_or(96)
}

fn xft_dpi(resources: &str) -> Option<u32> {
    resources.lines().find_map(|line| {
        let value = line.strip_prefix("Xft.dpi:")?.trim();
        value.parse::<f32>().ok().filter(|dpi| *dpi > 0.0).map(|dpi| dpi.round() as u32)
    })
}

/// There is no Windows Start host to invoke on Linux.
pub fn invoke_start_host_controlled() -> StartHostProbe {
    start_probe_from_observation(None)
}

pub fn probe_start_host_read_only() -> StartHostProbe {
    start_probe_from_observation(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xft_dpi_is_read_from_resources() {
        assert_eq!(xft_dpi("Xcursor.size: 24\nXft.dpi:\t144\n"), Some(144));
        assert_eq!(xft_dpi("Xcursor.size: 24\n"), None);
    }

    #[test]
    fn work_area_is_clipped_to_monitor() {
        let monitor = ScreenRect { left: 1920, top: 0, right: 3840, bottom: 1080 };
        let work = ScreenRect { left: 0, top: 32, right: 3840, bottom: 1040 };
        assert_eq!(
            intersect(&monitor, &work),
            Some(ScreenRect { left: 1920, top: 32, right: 3840, bottom: 1040 })
        );
    }
}
