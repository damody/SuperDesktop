use std::{
    ffi::{OsStr, OsString},
    fs,
    mem::size_of,
    os::windows::ffi::{OsStrExt as _, OsStringExt as _},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, HANDLE, WAIT_OBJECT_0,
            WAIT_TIMEOUT,
        },
        Globalization::{CSTR_EQUAL, CompareStringOrdinal},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW,
                TerminateProcess, WaitForSingleObject,
            },
        },
    },
    core::PWSTR,
};

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: the snapshot and process APIs return exclusively owned handles.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

const PROTECTED_IMAGES: &[&str] = &["superdesktop-app.exe", "superdesktop-guardian.exe"];
const HELPER_IMAGES: &[&str] = &[
    "shell-provider-host.exe",
    "notification-area-host.exe",
    "system-status-host.exe",
    "taskbar-state-host.exe",
    "superdesktop-indexed-search.exe",
];

pub const SUPERDESKTOP_ACTIVE: &str = "SuperDesktop is active. Close the preview or return to default Explorer on the taskbar, then retry.";

/// Closes a running SuperDesktop of this installation. Its guardian then brings
/// Explorer and the Windows taskbar back before it exits.
pub fn close_active_superdesktop(directory: &Path) -> Result<usize, String> {
    let applications = matching_processes(directory, &PROTECTED_IMAGES[..1])?;
    for (pid, inspected) in &applications {
        // SAFETY: `inspected` keeps this process identity alive while the
        // additional permission is requested; its image was verified above.
        let process = match unsafe { OpenProcess(PROCESS_TERMINATE, false, *pid) } {
            Ok(handle) => OwnedHandle(handle),
            Err(_) if has_exited(inspected, 0)? => continue,
            Err(error) => return Err(format!("open SuperDesktop {pid}: {error}")),
        };
        // SAFETY: as above.
        if let Err(error) = unsafe { TerminateProcess(process.0, 1) }
            && !has_exited(inspected, 0)?
        {
            return Err(format!("close SuperDesktop {pid}: {error}"));
        }
    }
    for (pid, process) in &applications {
        if !has_exited(process, 10_000)? {
            return Err(format!("SuperDesktop did not exit: {pid}"));
        }
    }
    for (pid, guardian) in matching_processes(directory, &PROTECTED_IMAGES[1..])? {
        if !has_exited(&guardian, 40_000)? {
            return Err(format!("SuperDesktop is still restoring Explorer: {pid}"));
        }
    }
    Ok(applications.len())
}

/// Closes only idle SuperDesktop helpers inside the requested installation.
/// An active desktop or Guardian blocks maintenance even through a directory alias.
pub fn quiesce_idle_superdesktop_helpers(directory: &Path) -> Result<usize, String> {
    let mut helpers = matching_helpers(directory)?;
    let mut stopped = Vec::new();
    for (pid, inspected) in helpers.drain(..) {
        if has_exited(&inspected, 0)? {
            continue;
        }
        // SAFETY: `inspected` keeps the process identity alive while the
        // additional permission is requested. The new handle is checked below.
        let process = match unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE,
                false,
                pid,
            )
        } {
            Ok(handle) => OwnedHandle(handle),
            Err(_) if has_exited(&inspected, 0)? => continue,
            Err(error) => return Err(format!("open installed helper {pid}: {error}")),
        };
        let Some(image) = running_image(&process)? else {
            continue;
        };
        if !is_in_directory(&image, directory)? || !has_name(&image, HELPER_IMAGES) {
            return Err(format!("installed helper changed during inspection: {pid}"));
        }
        // SAFETY: this exact owned handle was checked against the installation and helper list.
        if let Err(error) = unsafe { TerminateProcess(process.0, 1) }
            && !has_exited(&process, 0)?
        {
            return Err(format!("stop installed helper {pid}: {error}"));
        }
        stopped.push((pid, process));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    for (pid, process) in &stopped {
        let wait = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u32;
        if !has_exited(process, wait)? {
            return Err(format!("installed helper did not exit: {pid}"));
        }
    }
    if !matching_helpers(directory)?.is_empty() {
        return Err(
            "A SuperDesktop helper restarted during maintenance. Retry after it closes.".into(),
        );
    }
    Ok(stopped.len())
}

fn matching_helpers(directory: &Path) -> Result<Vec<(u32, OwnedHandle)>, String> {
    if !matching_processes(directory, PROTECTED_IMAGES)?.is_empty() {
        return Err(SUPERDESKTOP_ACTIVE.into());
    }
    matching_processes(directory, HELPER_IMAGES)
}

/// Running processes with one of these names whose image is in the directory.
fn matching_processes(directory: &Path, names: &[&str]) -> Result<Vec<(u32, OwnedHandle)>, String> {
    // SAFETY: the snapshot API accepts a process-only flag and returns an owned handle.
    let snapshot = OwnedHandle(
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
            .map_err(|error| format!("enumerate processes: {error}"))?,
    );
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: the handle is a process snapshot and `entry` has the required size.
    unsafe { Process32FirstW(snapshot.0, &mut entry) }
        .map_err(|error| format!("read process snapshot: {error}"))?;
    let mut helpers = Vec::new();
    loop {
        let length = entry
            .szExeFile
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = PathBuf::from(OsString::from_wide(&entry.szExeFile[..length]));
        if has_name(&name, names) {
            let pid = entry.th32ProcessID;
            // SAFETY: read-only inspection of a candidate from the process snapshot.
            let process = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    false,
                    pid,
                )
            };
            match process {
                Ok(handle) => {
                    let process = OwnedHandle(handle);
                    if let Some(image) = running_image(&process)?
                        && is_in_directory(&image, directory)?
                    {
                        if has_name(&image, names) {
                            helpers.push((pid, process));
                        }
                    }
                }
                Err(error) if error.code() == ERROR_INVALID_PARAMETER.to_hresult() => {}
                Err(error) => {
                    return Err(format!(
                        "could not inspect SuperDesktop process {pid}: {error}"
                    ));
                }
            }
        }
        // SAFETY: the same snapshot owns the cursor and `entry` remains writable.
        if let Err(error) = unsafe { Process32NextW(snapshot.0, &mut entry) } {
            if error.code() == ERROR_NO_MORE_FILES.to_hresult() {
                break;
            }
            return Err(format!("read next process: {error}"));
        }
    }
    Ok(helpers)
}

fn is_in_directory(image: &Path, directory: &Path) -> Result<bool, String> {
    let parent = image
        .parent()
        .ok_or_else(|| "process image has no directory".to_owned())?;
    Ok(installation_paths_equal(parent, directory))
}

pub fn installation_paths_equal(left: &Path, right: &Path) -> bool {
    let left: Vec<_> = left.as_os_str().encode_wide().collect();
    let right: Vec<_> = right.as_os_str().encode_wide().collect();
    // SAFETY: both slices hold the complete canonical UTF-16 directory names.
    unsafe { CompareStringOrdinal(&left, &right, true) == CSTR_EQUAL }
}

fn has_name(image: &Path, names: &[&str]) -> bool {
    image.file_name().is_some_and(|name| {
        names
            .iter()
            .any(|expected| name.eq_ignore_ascii_case(OsStr::new(expected)))
    })
}

fn running_image(process: &OwnedHandle) -> Result<Option<PathBuf>, String> {
    if has_exited(process, 0)? {
        return Ok(None);
    }
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    // SAFETY: `process` is live and `path` is writable for the reported capacity.
    match unsafe {
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        )
    } {
        Ok(()) => {
            let path = PathBuf::from(OsString::from_wide(&path[..len as usize]));
            match fs::canonicalize(&path) {
                Ok(path) => Ok(Some(path)),
                Err(_) if has_exited(process, 0)? => Ok(None),
                Err(error) => Err(format!("resolve process image {}: {error}", path.display())),
            }
        }
        Err(_) if has_exited(process, 0)? => Ok(None),
        Err(error) => Err(format!("read installed process image: {error}")),
    }
}

fn has_exited(process: &OwnedHandle, wait_ms: u32) -> Result<bool, String> {
    // SAFETY: process handles were opened with PROCESS_SYNCHRONIZE.
    match unsafe { WaitForSingleObject(process.0, wait_ms) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(format!(
            "wait for installed process: {}",
            std::io::Error::last_os_error()
        )),
    }
}
