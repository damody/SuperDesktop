//! Linux counterpart of `platform-win::common::disk_usage`.
//!
//! Lists mounted block-device file systems from `/proc/self/mounts` and
//! measures them with `statvfs`.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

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

pub fn read_fixed_volumes() -> std::io::Result<Vec<FixedVolume>> {
    let mounts = std::fs::read_to_string("/proc/self/mounts")?;
    Ok(parse_mounts(&mounts)
        .into_iter()
        .map(|(device, root)| FixedVolume {
            capacity: capacity(&root),
            label: volume_label(&device, &root),
            root,
        })
        .collect())
}

/// Block-device mounts (`/dev/…`), excluding snaps and duplicate devices
/// (bind mounts keep the first mount point).
fn parse_mounts(mounts: &str) -> Vec<(String, PathBuf)> {
    let mut seen = BTreeSet::new();
    let mut volumes = Vec::new();
    for line in mounts.lines() {
        let mut fields = line.split_whitespace();
        let (Some(device), Some(mount_point), Some(kind)) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        if !device.starts_with("/dev/") || device.starts_with("/dev/loop") || kind == "squashfs" {
            continue;
        }
        let mount_point = unescape_mount(mount_point);
        if mount_point.starts_with("/snap/") || mount_point.starts_with("/boot/efi") {
            continue;
        }
        if seen.insert(device.to_owned()) {
            volumes.push((device.to_owned(), PathBuf::from(mount_point)));
        }
    }
    volumes
}

/// `/proc/mounts` escapes space, tab, newline and backslash as octal.
fn unescape_mount(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && bytes[index + 1..index + 4].iter().all(u8::is_ascii_digit)
        {
            let digits = std::str::from_utf8(&bytes[index + 1..index + 4]).unwrap_or("0");
            out.push(u8::from_str_radix(digits, 8).unwrap_or(b'?'));
            index += 4;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn capacity(root: &Path) -> Option<DiskCapacity> {
    let path = CString::new(root.as_os_str().as_bytes()).ok()?;
    // SAFETY: zeroed statvfs is valid output storage.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is NUL-terminated and `stats` is writable.
    if unsafe { libc::statvfs(path.as_ptr(), &mut stats) } != 0 {
        return None;
    }
    let block = stats.f_frsize as u64;
    DiskCapacity::from_available(stats.f_blocks as u64 * block, stats.f_bavail as u64 * block)
}

fn volume_label(device: &str, root: &Path) -> Option<String> {
    let by_label = Path::new("/dev/disk/by-label");
    let device = Path::new(device).canonicalize().ok();
    if let (Some(device), Ok(entries)) = (device, std::fs::read_dir(by_label)) {
        for entry in entries.flatten() {
            if entry.path().canonicalize().ok().as_ref() == Some(&device) {
                return Some(unescape_label(&entry.file_name().to_string_lossy()));
            }
        }
    }
    (root == Path::new("/")).then(|| "System".to_owned())
}

/// udev escapes label characters as `\xNN`.
fn unescape_label(value: &str) -> String {
    let mut out = Vec::new();
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && bytes.get(index + 1) == Some(&b'x') && index + 3 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&value[index + 2..index + 4], 16) {
                out.push(byte);
                index += 4;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_block_device_mounts_and_skips_virtual_ones() {
        let mounts = "\
proc /proc proc rw 0 0
/dev/nvme0n1p2 / ext4 rw 0 0
/dev/nvme0n1p1 /boot/efi vfat rw 0 0
/dev/loop3 /snap/core/1 squashfs ro 0 0
/dev/sdb1 /media/user/My\\040Disk vfat rw 0 0
/dev/nvme0n1p2 /var/bind ext4 rw 0 0
";
        let volumes = parse_mounts(mounts);
        assert_eq!(
            volumes,
            vec![
                ("/dev/nvme0n1p2".to_owned(), PathBuf::from("/")),
                ("/dev/sdb1".to_owned(), PathBuf::from("/media/user/My Disk")),
            ]
        );
    }

    #[test]
    fn root_volume_reports_capacity() {
        let capacity = capacity(Path::new("/")).unwrap();
        assert!(capacity.total_bytes() >= capacity.available_bytes());
        assert!(capacity.used_percent() <= 100);
    }

    #[test]
    fn udev_label_escapes_are_decoded() {
        assert_eq!(unescape_label("My\\x20Disk"), "My Disk");
    }
}
