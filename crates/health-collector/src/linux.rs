use crate::config::Local;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

pub struct Sampler {
    probe: Local,
    previous_cpu: Option<(u64, u64)>,
    previous_disk: Option<(u64, Instant)>,
}

impl Sampler {
    pub fn new(probe: Local) -> Self {
        Self {
            probe,
            previous_cpu: None,
            previous_disk: None,
        }
    }

    pub fn sample(&mut self, procfs: &Path, sysfs: &Path) -> Result<f64, &'static str> {
        match &self.probe {
            Local::Cpu => {
                let raw = fs::read_to_string(procfs.join("stat"))
                    .map_err(|_| "CPU counters are unreadable.")?;
                let (busy, total) = cpu_ticks(&raw).ok_or("CPU counters are unavailable.")?;
                let prev = self.previous_cpu.replace((busy, total));
                let (prev_busy, prev_total) =
                    prev.ok_or("Waiting for two CPU counter readings.")?;
                let busy_delta = busy.checked_sub(prev_busy).ok_or("CPU counters reset.")?;
                let total_delta = total
                    .checked_sub(prev_total)
                    .filter(|n| *n > 0)
                    .ok_or("CPU counters did not advance.")?;
                Ok((100.0 * busy_delta as f64 / total_delta as f64).clamp(0.0, 100.0))
            }
            Local::Memory => {
                let raw = fs::read_to_string(procfs.join("meminfo"))
                    .map_err(|_| "Memory counters are unreadable.")?;
                memory_load(&raw).ok_or("MemTotal or MemAvailable is unavailable.")
            }
            Local::Temperature(sensor) => {
                let samples = match sensor {
                    Some(path) => number(&sysfs.join(path)).into_iter().collect(),
                    None => {
                        let mut samples = hwmon(sysfs, "temp");
                        samples.extend(
                            entries(&sysfs.join("class/thermal"))
                                .filter(|p| named(p, "thermal_zone", ""))
                                .filter_map(|p| number(&p.join("temp"))),
                        );
                        samples
                    }
                };
                samples
                    .into_iter()
                    .map(|n| n / 1_000.0)
                    .filter(|n| (-100.0..=200.0).contains(n))
                    .max_by(f64::total_cmp)
                    .ok_or("No readable temperature sensor.")
            }
            Local::Fan(sensor) => {
                let samples = match sensor {
                    Some(path) => number(&sysfs.join(path)).into_iter().collect(),
                    None => hwmon(sysfs, "fan"),
                };
                samples
                    .into_iter()
                    .filter(|n| *n >= 0.0)
                    .min_by(f64::total_cmp)
                    .ok_or("No readable fan speed sensor.")
            }
            Local::DiskSpace(path) => disk_space(path),
            Local::DiskIo(device) => {
                let raw = fs::read_to_string(procfs.join("diskstats"))
                    .map_err(|_| "Disk I/O counters are unreadable.")?;
                let busy_ms =
                    disk_busy_ms(&raw, device).ok_or("Disk device was not found in diskstats.")?;
                let now = Instant::now();
                let (previous_ms, before) = self
                    .previous_disk
                    .replace((busy_ms, now))
                    .ok_or("Waiting for two disk I/O counter readings.")?;
                let delta = busy_ms
                    .checked_sub(previous_ms)
                    .ok_or("Disk I/O counters reset.")?;
                let elapsed_ms = now.duration_since(before).as_secs_f64() * 1_000.0;
                Ok((100.0 * delta as f64 / elapsed_ms.max(0.001)).clamp(0.0, 100.0))
            }
        }
    }
}

fn cpu_ticks(raw: &str) -> Option<(u64, u64)> {
    let mut iter = raw.lines().next()?.split_whitespace();
    if iter.next()? != "cpu" {
        return None;
    }
    // user, nice, system, idle, iowait, irq, softirq, steal. guest time is already in user/nice.
    let mut ticks = [0u64; 8];
    for tick in &mut ticks {
        *tick = iter.next()?.parse().ok()?;
    }
    let total = ticks.into_iter().try_fold(0u64, u64::checked_add)?;
    Some((total - ticks[3] - ticks[4], total))
}

fn memory_load(raw: &str) -> Option<f64> {
    let get = |key: &str| -> Option<u64> {
        raw.lines()
            .find_map(|line| line.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    let total = get("MemTotal:").filter(|n| *n > 0)?;
    let available = get("MemAvailable:")?;
    Some(100.0 * total.saturating_sub(available) as f64 / total as f64)
}

fn disk_busy_ms(raw: &str, device: &str) -> Option<u64> {
    raw.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        if fields.nth(2)? != device {
            return None;
        }
        fields.nth(9)?.parse().ok()
    })
}

fn disk_space(path: &Path) -> Result<f64, &'static str> {
    let stat = rustix::fs::statvfs(path).map_err(|_| "Filesystem usage is unreadable.")?;
    let used = stat.f_blocks.saturating_sub(stat.f_bfree);
    let total = used.saturating_add(stat.f_bavail);
    if total == 0 {
        return Err("Filesystem does not report usable space.");
    }
    Ok(100.0 * used as f64 / total as f64)
}

fn number(path: &Path) -> Option<f64> {
    fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
}

fn entries(path: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
}

fn named(path: &Path, prefix: &str, suffix: &str) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(prefix))
        .and_then(|name| name.strip_suffix(suffix))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()))
}

fn hwmon(sysfs: &Path, prefix: &str) -> Vec<f64> {
    entries(&sysfs.join("class/hwmon"))
        .filter(|p| named(p, "hwmon", ""))
        .flat_map(|p| entries(&p).filter(|entry| named(entry, prefix, "_input")))
        .filter_map(|p| number(&p))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_does_not_double_count_guest_time() {
        assert_eq!(
            cpu_ticks("cpu 10 2 3 82 5 1 2 3 17 6\ncpu0 0\n"),
            Some((21, 108))
        );
    }

    #[test]
    fn memory_uses_available_instead_of_free() {
        assert_eq!(
            memory_load("MemTotal: 1000 kB\nMemFree: 100 kB\nMemAvailable: 650 kB\n"),
            Some(35.0)
        );
        assert!(memory_load("MemTotal: 1000 kB\nMemFree: 100 kB\n").is_none());
    }

    #[test]
    fn selects_disk_and_reads_busy_time() {
        let metrics = "259 0 nvme0n1 1 2 3 4 5 6 7 8 9 42 12\n8 0 sda 1 2 3 4 5 6 7 8 9 99 12\n";
        assert_eq!(disk_busy_ms(metrics, "nvme0n1"), Some(42));
        assert_eq!(disk_busy_ms(metrics, "sda"), Some(99));
        assert_eq!(disk_busy_ms(metrics, "sdb"), None);
    }
}
