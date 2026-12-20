//! Linux counterpart of `platform-win::common::system_performance`, read from
//! `/proc`.

use std::cmp::Reverse;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTimes {
    idle: u64,
    /// Kernel time including idle, matching the Windows counter's meaning so
    /// the shared delta formula below stays identical.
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

pub fn read_system_performance() -> SystemPerformance {
    SystemPerformance {
        cpu: std::fs::read_to_string("/proc/stat").ok().and_then(|stat| parse_cpu(&stat)),
        memory: std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|meminfo| parse_memory(&meminfo)),
        process_count: process_ids().map(|ids| ids.len() as u32),
    }
}

/// Aggregate `cpu` line: user nice system idle iowait irq softirq steal.
fn parse_cpu(stat: &str) -> Option<CpuTimes> {
    let line = stat.lines().find(|line| line.starts_with("cpu "))?;
    let values = line
        .split_whitespace()
        .skip(1)
        .map(|value| value.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let field = |index: usize| values.get(index).copied().unwrap_or(0);
    let idle = field(3) + field(4);
    let system = field(2) + field(5) + field(6) + field(7);
    Some(CpuTimes {
        idle,
        kernel: system + idle,
        user: field(0) + field(1),
        group: None,
    })
}

fn parse_memory(meminfo: &str) -> Option<PhysicalMemory> {
    let value = |key: &str| {
        meminfo.lines().find_map(|line| {
            let rest = line.strip_prefix(key)?.strip_prefix(':')?;
            rest.split_whitespace().next()?.parse::<u64>().ok().map(|kib| kib * 1024)
        })
    };
    let total = value("MemTotal")?;
    let available = value("MemAvailable")?;
    (total > 0 && available <= total).then_some(PhysicalMemory {
        used_bytes: total - available,
        total_bytes: total,
    })
}

fn process_ids() -> Option<Vec<u32>> {
    Some(
        std::fs::read_dir("/proc")
            .ok()?
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
            .collect(),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessMemoryRow {
    pub process_id: u32,
    pub image_name: String,
    pub memory: Option<ProcessMemory>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessMemory {
    /// Anonymous resident plus swapped memory (`RssAnon` + `VmSwap`), the
    /// closest analogue of Windows private bytes.
    pub private_bytes: u64,
    /// Resident set size (`VmRSS`).
    pub working_set_bytes: u64,
}

pub fn read_process_memory() -> std::io::Result<Vec<ProcessMemoryRow>> {
    let mut rows = process_ids()
        .ok_or_else(|| std::io::Error::other("/proc is unavailable"))?
        .into_iter()
        .filter_map(|process_id| {
            // Processes may exit between listing and reading; skip them.
            let status = std::fs::read_to_string(format!("/proc/{process_id}/status")).ok()?;
            let mut row = parse_status(process_id, &status);
            // `Name:` is cut to 15 bytes; prefer the executable's file name.
            if let Some(name) = std::fs::read_link(format!("/proc/{process_id}/exe"))
                .ok()
                .and_then(|path| Some(path.file_name()?.to_str()?.to_owned()))
            {
                row.image_name = name;
            }
            Some(row)
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| {
        (
            Reverse(row.memory.map(|memory| memory.private_bytes)),
            row.process_id,
        )
    });
    Ok(rows)
}

fn parse_status(process_id: u32, status: &str) -> ProcessMemoryRow {
    let text = |key: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix(':').map(str::trim))
    };
    let kib = |key: &str| {
        text(key)
            .and_then(|value| value.split_whitespace().next()?.parse::<u64>().ok())
            .map(|value| value * 1024)
    };
    // Kernel threads have no VmRSS and therefore no memory row.
    let memory = kib("VmRSS").map(|resident| ProcessMemory {
        private_bytes: kib("RssAnon").unwrap_or(0) + kib("VmSwap").unwrap_or(0),
        working_set_bytes: resident,
    });
    ProcessMemoryRow {
        process_id,
        image_name: text("Name").unwrap_or_default().to_owned(),
        memory,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_delta_accounts_for_idle_and_rejects_incompatible_samples() {
        let previous = parse_cpu("cpu  10 0 10 20 0 0 0 0 0 0\n").unwrap();
        let current = parse_cpu("cpu  30 0 30 70 0 0 0 0 0 0\n").unwrap();
        // 40 active of 90 total ticks.
        assert_eq!(current.utilization_since(previous), Some(44));
        assert_eq!(previous.utilization_since(previous), None);
        assert_eq!(previous.utilization_since(current), None);
    }

    #[test]
    fn meminfo_uses_available_memory() {
        let memory = parse_memory("MemTotal: 1000 kB\nMemFree: 100 kB\nMemAvailable: 400 kB\n").unwrap();
        assert_eq!(memory.total_bytes, 1_024_000);
        assert_eq!(memory.used_bytes, 614_400);
    }

    #[test]
    fn lists_process_memory_for_the_current_process() {
        let rows = read_process_memory().expect("process list");
        let row = rows
            .iter()
            .find(|row| row.process_id == std::process::id())
            .expect("current process");
        let memory = row.memory.expect("current process memory");
        let executable = std::env::current_exe().expect("current executable");
        assert_eq!(
            Some(row.image_name.as_str()),
            executable.file_name().and_then(|name| name.to_str())
        );
        assert!(memory.private_bytes > 0 && memory.working_set_bytes > 0);
        assert!(rows.windows(2).all(|pair| {
            pair[0].memory.map(|value| value.private_bytes)
                >= pair[1].memory.map(|value| value.private_bytes)
        }));
    }

    #[test]
    fn supplies_live_system_totals() {
        let first = read_system_performance();
        let memory = first.memory.expect("physical memory counters");
        assert!(memory.total_bytes > 0 && memory.used_bytes <= memory.total_bytes);
        assert!(first.process_count.unwrap_or_default() > 0);
        std::thread::sleep(std::time::Duration::from_millis(150));
        let cpu = read_system_performance().cpu.expect("CPU totals");
        assert!(cpu.utilization_since(first.cpu.expect("CPU baseline")).is_some());
    }
}
