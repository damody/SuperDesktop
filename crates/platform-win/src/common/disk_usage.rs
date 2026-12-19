use std::path::PathBuf;

use windows::{
    Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    },
    core::{Error, PCWSTR},
};

const DRIVE_FIXED: u32 = 3;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FixedVolume {
    pub root: PathBuf,
    pub label: Option<String>,
    pub capacity: Option<DiskCapacity>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiskCapacity {
    available_bytes: u64,
    total_bytes: u64,
}

impl DiskCapacity {
    fn from_available(total_bytes: u64, available_bytes: u64) -> Option<Self> {
        (total_bytes > 0 && available_bytes <= total_bytes).then_some(Self {
            available_bytes,
            total_bytes,
        })
    }

    pub fn available_bytes(self) -> u64 {
        self.available_bytes
    }

    pub fn total_bytes(self) -> u64 {
        self.total_bytes
    }

    pub fn used_percent(self) -> u8 {
        let used = self.total_bytes - self.available_bytes;
        (100.0 * used as f64 / self.total_bytes as f64).round() as u8
    }
}

fn drive_letters(mask: u32) -> impl Iterator<Item = u8> {
    (0..26)
        .filter(move |index| mask & (1u32 << index) != 0)
        .map(|index| b'A' + index as u8)
}

fn read_fixed_volume(letter: u8) -> Option<FixedVolume> {
    let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
    let wide_root = PCWSTR(root.as_ptr());
    // SAFETY: the drive root is NUL-terminated and valid through each synchronous call.
    if unsafe { GetDriveTypeW(wide_root) } != DRIVE_FIXED {
        return None;
    }
    let mut available = 0;
    let mut total = 0;
    let mut label = [0u16; 261];
    // SAFETY: the capacity outputs and label buffer are valid writable storage.
    let capacity =
        unsafe { GetDiskFreeSpaceExW(wide_root, Some(&mut available), Some(&mut total), None) }
            .ok()
            .and_then(|()| DiskCapacity::from_available(total, available));
    let label =
        unsafe { GetVolumeInformationW(wide_root, Some(&mut label), None, None, None, None) }
            .ok()
            .and_then(|()| {
                let end = label
                    .iter()
                    .position(|unit| *unit == 0)
                    .unwrap_or(label.len());
                (end != 0).then(|| String::from_utf16_lossy(&label[..end]))
            });
    Some(FixedVolume {
        root: PathBuf::from(format!("{}:\\", char::from(letter))),
        label,
        capacity,
    })
}

pub fn read_fixed_volumes() -> windows::core::Result<Vec<FixedVolume>> {
    // SAFETY: this query has no arguments and only returns the current drive-letter mask.
    let drives = unsafe { GetLogicalDrives() };
    if drives == 0 {
        return Err(Error::from_thread());
    }
    Ok(drive_letters(drives)
        .filter_map(read_fixed_volume)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_letter_mask_ignores_reserved_bits() {
        assert_eq!(
            drive_letters((1 << 2) | (1 << 25) | (1 << 31)).collect::<Vec<_>>(),
            b"CZ"
        );
    }

    #[test]
    fn capacity_uses_the_same_quota_scope_and_keeps_full_volume_width() {
        let total = 4u64 << 40;
        assert_eq!(
            DiskCapacity::from_available(total, total / 4)
                .unwrap()
                .used_percent(),
            75
        );
        assert_eq!(
            DiskCapacity::from_available(total, total)
                .unwrap()
                .used_percent(),
            0
        );
        assert!(DiskCapacity::from_available(0, 0).is_none());
        assert!(DiskCapacity::from_available(total, total + 1).is_none());
    }

    #[test]
    fn windows_reports_fixed_volume_roots() {
        let volumes = read_fixed_volumes().expect("fixed volumes");
        let system_drive = std::env::var("SystemDrive").expect("Windows system drive");
        let root = PathBuf::from(format!("{system_drive}\\"));
        let system = volumes
            .iter()
            .find(|volume| volume.root == root)
            .expect("fixed Windows system volume");
        let capacity = system.capacity.expect("Windows system volume capacity");
        assert!(capacity.total_bytes > 0 && capacity.available_bytes <= capacity.total_bytes);
    }
}
