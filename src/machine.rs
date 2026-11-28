//! The machine that invoked the tool. Core counts and memory come from the host.
//! macOS uses `sysctl`. Other systems use `/proc` and `ps`.

#[cfg(target_os = "macos")]
use std::process::Command;

use crate::model::MachineStamp;
use crate::util::{hostname, sha256_hex};

/// One gibibyte, the share of detected memory assigned to one job. It is a
/// scaling unit, not a target machine.
const BYTES_PER_JOB: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct Machine {
    pub stamp: MachineStamp,
}

impl Machine {
    pub fn detect() -> Self {
        let logical = std::thread::available_parallelism()
            .map(|n| u32::try_from(n.get()).unwrap_or(1))
            .unwrap_or(1);
        Self {
            stamp: detect_os(logical),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn synthetic(stamp: MachineStamp) -> Self {
        Self { stamp }
    }
}

/// Jobs follow the detected performance cores and the detected memory.
/// An explicit `--jobs` value replaces the formula. Warning-level memory
/// pressure collapses the formula to one job so a loaded machine is not asked
/// for a parallel build.
pub fn job_cap(machine: &Machine, requested: Option<usize>) -> usize {
    if let Some(jobs) = requested {
        return jobs.max(1);
    }
    if matches!(machine.stamp.pressure.as_str(), "warning" | "critical") {
        return 1;
    }
    let perf = machine
        .stamp
        .perf_logical
        .filter(|count| *count > 0)
        .unwrap_or(machine.stamp.logical_cpus)
        .max(1);
    let by_cores = (perf as usize / 2).max(1);
    let by_mem = machine
        .stamp
        .memory_bytes
        .filter(|bytes| *bytes > 0)
        .map(|bytes| usize::try_from((bytes / BYTES_PER_JOB).max(1)).unwrap_or(by_cores))
        .unwrap_or(by_cores);
    by_cores.min(by_mem).max(1)
}

pub fn timings_noisy(machine: &Machine) -> bool {
    if matches!(machine.stamp.pressure.as_str(), "warning" | "critical") {
        return true;
    }
    match machine.stamp.load {
        Some(load) => load > f64::from(machine.stamp.logical_cpus.max(1)),
        None => false,
    }
}

fn fingerprint(stamp: &MachineStamp) -> String {
    let memory = stamp.memory_bytes.unwrap_or(0);
    let perf = stamp.perf_logical.unwrap_or(0);
    // Exclude volatile hostname (e.g. macOS Wi-Fi/VPN changes) so local gates stay comparable.
    sha256_hex(
        format!(
            "{}|{}|{}|{}|{}|{}",
            stamp.os, stamp.arch, stamp.chip, memory, stamp.logical_cpus, perf
        )
        .as_bytes(),
    )
}

fn finish(mut stamp: MachineStamp) -> MachineStamp {
    stamp.fingerprint = fingerprint(&stamp);
    stamp
}

#[cfg(target_os = "macos")]
fn detect_os(logical: u32) -> MachineStamp {
    let perf_logical = sysctl_u32("hw.perflevel0.logicalcpu");
    let perf_physical = sysctl_u32("hw.perflevel0.physicalcpu");
    let eff_logical = sysctl_u32("hw.perflevel1.logicalcpu");
    let eff_physical = sysctl_u32("hw.perflevel1.physicalcpu");
    let memory_bytes = sysctl_u64("hw.memsize");
    let chip = sysctl_string("machdep.cpu.brand_string").unwrap_or_else(arch_name);
    let os_version = sysctl_string("kern.osproductversion")
        .or_else(|| sysctl_string("kern.osrelease"))
        .unwrap_or_else(|| "unknown".to_string());
    let pressure = sysctl_string("kern.memorystatus_vm_pressure_level")
        .map(|level| pressure_label(&level).to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let load = sysctl_string("vm.loadavg").and_then(|text| parse_loadavg(&text));
    finish(MachineStamp {
        hostname: hostname(),
        os: "macos".to_string(),
        arch: arch_name(),
        chip,
        os_version,
        logical_cpus: sysctl_u32("hw.ncpu").unwrap_or(logical),
        perf_logical: perf_logical.or(perf_physical),
        perf_physical,
        eff_logical: eff_logical.or(eff_physical),
        eff_physical,
        memory_bytes,
        pressure,
        load,
        fingerprint: String::new(),
    })
}

#[cfg(not(target_os = "macos"))]
fn detect_os(logical: u32) -> MachineStamp {
    let memory_bytes = meminfo_bytes();
    let chip = cpuinfo_model().unwrap_or_else(arch_name);
    let os_version = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    let pressure = pressure_linux();
    let load = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|text| {
            text.split_whitespace()
                .next()
                .and_then(|item| item.parse().ok())
        });
    finish(MachineStamp {
        hostname: hostname(),
        os: std::env::consts::OS.to_string(),
        arch: arch_name(),
        chip,
        os_version,
        logical_cpus: logical,
        perf_logical: None,
        perf_physical: None,
        eff_logical: None,
        eff_physical: None,
        memory_bytes,
        pressure,
        load,
        fingerprint: String::new(),
    })
}

fn arch_name() -> String {
    std::env::consts::ARCH.to_string()
}

#[cfg(target_os = "macos")]
fn sysctl_string(key: &str) -> Option<String> {
    let out = Command::new("sysctl").args(["-n", key]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(target_os = "macos")]
fn sysctl_u32(key: &str) -> Option<u32> {
    sysctl_string(key).and_then(|text| text.parse().ok())
}

#[cfg(target_os = "macos")]
fn sysctl_u64(key: &str) -> Option<u64> {
    sysctl_string(key).and_then(|text| text.parse().ok())
}

#[cfg(target_os = "macos")]
fn parse_loadavg(text: &str) -> Option<f64> {
    // `{ 1.23 1.11 1.00 }`
    text.split_whitespace()
        .find(|part| part.parse::<f64>().is_ok())
        .and_then(|part| part.parse().ok())
}

/// Apple's `kern.memorystatus_vm_pressure_level` values: 1 is the normal state, 2 warning and
/// 4 critical. Nothing else is a level macOS reports.
#[cfg(target_os = "macos")]
fn pressure_label(level: &str) -> &'static str {
    match level.trim() {
        "1" => "normal",
        "2" => "warning",
        "4" => "critical",
        _ => "unknown",
    }
}

#[cfg(not(target_os = "macos"))]
fn meminfo_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn cpuinfo_model() -> Option<String> {
    let text = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("model name") {
            let name = rest.trim_start_matches([' ', ':', '\t']).trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn pressure_linux() -> String {
    let Ok(text) = std::fs::read_to_string("/proc/pressure/memory") else {
        return "unknown".to_string();
    };
    let Some(line) = text.lines().find(|line| line.starts_with("some")) else {
        return "unknown".to_string();
    };
    let Some(avg) = line
        .split_whitespace()
        .find_map(|part| part.strip_prefix("avg10="))
    else {
        return "unknown".to_string();
    };
    let Ok(value) = avg.parse::<f64>() else {
        return "unknown".to_string();
    };
    if value >= 10.0 {
        "critical".to_string()
    } else if value >= 1.0 {
        "warning".to_string()
    } else {
        "normal".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::{job_cap, Machine};
    use crate::model::MachineStamp;

    fn stamp(perf: Option<u32>, logical: u32, memory: Option<u64>, pressure: &str) -> Machine {
        Machine::synthetic(MachineStamp {
            hostname: "h".into(),
            os: "test".into(),
            arch: "test".into(),
            chip: "test".into(),
            os_version: "0".into(),
            logical_cpus: logical,
            perf_logical: perf,
            perf_physical: perf,
            eff_logical: None,
            eff_physical: None,
            memory_bytes: memory,
            pressure: pressure.into(),
            load: None,
            fingerprint: "fp".into(),
        })
    }

    #[test]
    fn jobs_scale_with_cores_and_memory() {
        let gib = 1024 * 1024 * 1024;
        assert_eq!(
            job_cap(&stamp(Some(16), 20, Some(64 * gib), "normal"), None),
            8
        );
        assert_eq!(
            job_cap(&stamp(Some(4), 4, Some(2 * gib), "normal"), None),
            2
        );
        assert_eq!(job_cap(&stamp(None, 2, None, "normal"), None), 1);
        assert_eq!(
            job_cap(&stamp(Some(16), 20, Some(64 * gib), "warning"), None),
            1
        );
        assert_eq!(
            job_cap(&stamp(Some(16), 20, Some(64 * gib), "normal"), Some(3)),
            3
        );
    }

    #[test]
    fn detect_returns_a_fingerprint() {
        let machine = Machine::detect();
        assert!(machine.stamp.logical_cpus >= 1);
        assert!(!machine.stamp.fingerprint.is_empty());
        assert_eq!(
            machine.stamp.fingerprint,
            Machine::detect().stamp.fingerprint
        );
    }

    #[test]
    fn fingerprint_ignores_hostname_and_tracks_hardware() {
        let mut a = stamp(Some(8), 10, Some(16 * 1024 * 1024 * 1024), "normal").stamp;
        a.hostname = "laptop-home.local".into();
        let mut b = a.clone();
        b.hostname = "laptop-vpn.corp".into();
        assert_eq!(
            super::finish(a.clone()).fingerprint,
            super::finish(b).fingerprint
        );

        let mut diff_chip = a.clone();
        diff_chip.chip = "other-cpu".into();
        assert_ne!(
            super::finish(a.clone()).fingerprint,
            super::finish(diff_chip).fingerprint
        );

        let mut diff_mem = a.clone();
        diff_mem.memory_bytes = Some(32 * 1024 * 1024 * 1024);
        assert_ne!(
            super::finish(a).fingerprint,
            super::finish(diff_mem).fingerprint
        );
    }
    /// macOS reports 1 when memory is fine: a Mac at rest is not a machine under pressure.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_macs_pressure_level_one_is_normal_two_warning_and_four_critical() {
        use super::pressure_label;
        assert_eq!(pressure_label("1"), "normal");
        assert_eq!(pressure_label("2\n"), "warning");
        assert_eq!(pressure_label("4"), "critical");
        assert_eq!(pressure_label("0"), "unknown");
        assert_eq!(pressure_label("3"), "unknown");
    }
}
