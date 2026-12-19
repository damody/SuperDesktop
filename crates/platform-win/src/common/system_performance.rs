use std::mem::size_of;

use windows::Win32::{
    Foundation::FILETIME,
    System::{
        ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION},
        SystemInformation::GROUP_AFFINITY,
        Threading::{
            GetActiveProcessorGroupCount, GetCurrentThread, GetSystemTimes, GetThreadGroupAffinity,
        },
    },
};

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

fn cpu_times() -> Option<CpuTimes> {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let file_time =
        |value: FILETIME| (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime);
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
        let total = info.PhysicalTotal.checked_mul(info.PageSize)? as u64;
        let free = info.PhysicalAvailable.checked_mul(info.PageSize)? as u64;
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
