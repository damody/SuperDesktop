//! Linux counterpart of `platform-win::common::native_window`.
//!
//! Only the process resource snapshot is meaningful on Linux; the borrowed
//! HWND subclass bridge has no equivalent (GPUI owns the X11/Wayland surface).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceSnapshot {
    /// Open file descriptors (`/proc/self/fd`), the Linux analogue of handles.
    pub process_handles: u32,
    pub user_objects: u32,
    pub gdi_objects: u32,
}

pub fn resource_snapshot() -> Result<ResourceSnapshot, &'static str> {
    let descriptors = std::fs::read_dir("/proc/self/fd")
        .map_err(|_| "process-handle-snapshot")?
        .count();
    Ok(ResourceSnapshot {
        process_handles: u32::try_from(descriptors).unwrap_or(u32::MAX),
        user_objects: 0,
        gdi_objects: 0,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn snapshot_counts_open_descriptors() {
        let snapshot = super::resource_snapshot().unwrap();
        assert!(snapshot.process_handles >= 3);
    }
}
