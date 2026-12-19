use std::{cmp::Reverse, mem::size_of};

use windows::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, FILETIME},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        ProcessStatus::{
            K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
            PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        },
        SystemInformation::{GROUP_AFFINITY, GetSystemTimeAsFileTime},
        Threading::{
            GetActiveProcessorGroupCount, GetCurrentThread, GetProcessTimes, GetSystemTimes,
            GetThreadGroupAffinity, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};
use windows::core::{HRESULT, Owned};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTimes {
    idle: u64,
    kernel: u64,
    user: u64,
    pub group: Option<u16>,
}

impl CpuTimes {
    pub fn utilization_since(self, previous: Self) -> Option<u8> {
        if self.group != previous.group {
            return None;
        }
        let idle = self.idle.checked_sub(previous.idle)?;
        let kernel = self.kernel.checked_sub(previous.kernel)?;
        let user = self.user.checked_sub(previous.user)?;
        let total = kernel.checked_add(user)?;
        // The Windows kernel counter includes idle time.
        let active = kernel.checked_sub(idle)?.checked_add(user)?;
        (total > 0).then(|| (100.0 * active as f64 / total as f64).round() as u8)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysicalMemory {
    pub used_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemPerformance {
    pub cpu: Option<CpuTimes>,
    pub memory: Option<PhysicalMemory>,
    pub process_count: Option<u32>,
}

fn file_time(value: FILETIME) -> u64 {
    (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
}

fn cpu_times() -> Option<CpuTimes> {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();

    // SAFETY: outputs are initialized and are written synchronously. The thread
    // handle is the current-thread pseudo-handle and requires no close.
    unsafe {
        let group = if GetActiveProcessorGroupCount() > 1 {
            let mut affinity = GROUP_AFFINITY::default();
            if !GetThreadGroupAffinity(GetCurrentThread(), &mut affinity).as_bool() {
                return None;
            }
            Some(affinity.Group)
        } else {
            None
        };
        GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).ok()?;
        Some(CpuTimes {
            idle: file_time(idle),
            kernel: file_time(kernel),
            user: file_time(user),
            group,
        })
    }
}

pub fn read_system_performance() -> SystemPerformance {
    let length = size_of::<PERFORMANCE_INFORMATION>() as u32;
    let mut information = PERFORMANCE_INFORMATION {
        cb: length,
        ..Default::default()
    };
    // SAFETY: the buffer is initialized, writable and sized for the Win32 structure.
    let available = unsafe { K32GetPerformanceInfo(&mut information, length).as_bool() };
    let memory = available.then_some(information).and_then(|info| {
        let total = (info.PhysicalTotal as u64).checked_mul(info.PageSize as u64)?;
        let free = (info.PhysicalAvailable as u64).checked_mul(info.PageSize as u64)?;
        (total > 0).then_some(PhysicalMemory {
            used_bytes: total.checked_sub(free)?,
            total_bytes: total,
        })
    });
    SystemPerformance {
        cpu: cpu_times(),
        memory,
        process_count: available.then_some(information.ProcessCount),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessMemoryRow {
    pub process_id: u32,
    pub image_name: String,
    pub memory: Option<ProcessMemory>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessMemory {
    pub private_bytes: u64,
    pub working_set_bytes: u64,
}

fn process_memory(process_id: u32, snapshot_started: u64) -> Option<ProcessMemory> {
    if process_id == 0 {
        return None;
    }
    // SAFETY: the non-inheritable handle grants only query access and is closed on drop.
    let process = unsafe {
        Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id).ok()?)
    };
    let mut created = FILETIME::default();
    let mut _exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let length = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: length,
        ..Default::default()
    };
    // SAFETY: both calls write initialized buffers with the complete Win32 structure sizes.
    unsafe {
        GetProcessTimes(*process, &mut created, &mut _exited, &mut kernel, &mut user).ok()?;
        // Do not attach statistics from a reused PID to an older snapshot name.
        if file_time(created) > snapshot_started {
            return None;
        }
        K32GetProcessMemoryInfo(
            *process,
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            length,
        )
        .as_bool()
        .then_some(ProcessMemory {
            private_bytes: counters.PrivateUsage as u64,
            working_set_bytes: counters.WorkingSetSize as u64,
        })
    }
}

pub fn read_process_memory() -> windows::core::Result<Vec<ProcessMemoryRow>> {
    // SAFETY: the snapshot requests process metadata only and owns its returned handle.
    let (snapshot_started, snapshot) = unsafe {
        let started = file_time(GetSystemTimeAsFileTime());
        let snapshot = Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?);
        (started, snapshot)
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: the snapshot and output record remain valid throughout enumeration.
    unsafe { Process32FirstW(*snapshot, &mut entry)? };
    let mut rows = Vec::new();
    loop {
        let image_end = entry
            .szExeFile
            .iter()
            .position(|code| *code == 0)
            .unwrap_or(entry.szExeFile.len());
        rows.push(ProcessMemoryRow {
            process_id: entry.th32ProcessID,
            image_name: String::from_utf16_lossy(&entry.szExeFile[..image_end]),
            memory: process_memory(entry.th32ProcessID, snapshot_started),
        });
        match unsafe { Process32NextW(*snapshot, &mut entry) } {
            Ok(()) => {}
            Err(error) if error.code() == HRESULT::from_win32(ERROR_NO_MORE_FILES.0) => break,
            Err(error) => return Err(error),
        }
    }
    rows.sort_by_key(|row| {
        (
            Reverse(row.memory.map(|memory| memory.private_bytes)),
            row.process_id,
        )
    });
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_delta_accounts_for_idle_and_rejects_incompatible_samples() {
        let previous = CpuTimes {
            idle: 20,
            kernel: 40,
            user: 30,
            group: None,
        };
        let current = CpuTimes {
            idle: 70,
            kernel: 100,
            user: 70,
            group: None,
        };
        assert_eq!(current.utilization_since(previous), Some(50));
        assert_eq!(previous.utilization_since(previous), None);
        assert_eq!(previous.utilization_since(current), None);
        assert_eq!(
            CpuTimes {
                group: Some(2),
                ..current
            }
            .utilization_since(previous),
            None
        );
        assert_eq!(
            CpuTimes {
                idle: 90,
                ..current
            }
            .utilization_since(previous),
            None
        );
    }

    #[test]
    fn windows_lists_process_memory_for_the_current_process() {
        let rows = read_process_memory().expect("process snapshot");
        let row = rows
            .iter()
            .find(|row| row.process_id == std::process::id())
            .expect("current process");
        let memory = row.memory.expect("current process memory");
        assert!(!row.image_name.is_empty());
        assert!(memory.private_bytes > 0 && memory.working_set_bytes > 0);
        assert!(rows.windows(2).all(|pair| {
            pair[0].memory.map(|value| value.private_bytes)
                >= pair[1].memory.map(|value| value.private_bytes)
        }));
    }

    #[test]
    fn windows_supplies_live_system_totals() {
        let first = read_system_performance();
        let memory = first.memory.expect("physical memory counters");
        assert!(memory.total_bytes > 0 && memory.used_bytes <= memory.total_bytes);
        assert!(first.process_count.unwrap_or_default() > 0);
        std::thread::sleep(std::time::Duration::from_millis(150));
        let cpu = read_system_performance().cpu.expect("CPU totals");
        assert!(
            cpu.utilization_since(first.cpu.expect("CPU baseline"))
                .is_some()
        );
    }
}
