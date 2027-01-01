//! The machine: its processor, memory, disk and load. /proc shows them in a container too.

use std::{fs, time::Duration};

use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    /// Percent of all cores together.
    cpu: f64,
    cores: usize,
    mem_total: u64,
    mem_used: u64,
    disk: u64,
    disk_total: u64,
    load: Vec<f64>,
    uptime: f64,
}

/// Time the processor spent since the start, in all and doing nothing.
#[derive(Debug, Clone, Copy, Default)]
struct Cpu {
    idle: u64,
    total: u64,
}

fn cpu(stat: &str) -> (Cpu, usize) {
    let mut all = Cpu::default();
    let mut cores = 0;
    for line in stat.lines().filter(|l| l.starts_with("cpu")) {
        let mut words = line.split_ascii_whitespace();
        if words.next() != Some("cpu") {
            cores += 1;
            continue;
        }
        for (i, n) in words.map(|w| w.parse::<u64>().unwrap_or(0)).enumerate() {
            all.total += n;
            // Idle, and waiting for the disk.
            if i == 3 || i == 4 {
                all.idle += n;
            }
        }
    }
    (all, cores)
}

fn percent(before: Cpu, now: Cpu) -> f64 {
    // A counter that went back is that of another start.
    let Some(total) = now.total.checked_sub(before.total).filter(|t| *t > 0) else { return 0.0 };
    let idle = now.idle.saturating_sub(before.idle);
    ((1.0 - idle as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
}

/// All memory and what is in use, in bytes.
fn memory(info: &str) -> (u64, u64) {
    let of = |name: &str| info.lines().find_map(|l| l.strip_prefix(name)?.split_ascii_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0) * 1024;
    let total = of("MemTotal:");
    (total, total.saturating_sub(of("MemAvailable:")))
}

#[derive(Default)]
pub struct Machine {
    last: Option<Cpu>,
}

impl Machine {
    pub async fn look(&mut self, data: &str) -> Host {
        let read = |file: &str| fs::read_to_string(file).unwrap_or_default();
        let numbers = |text: String| text.split_ascii_whitespace().map_while(|w| w.parse::<f64>().ok()).collect::<Vec<_>>();
        let (mut now, cores) = cpu(&read("/proc/stat"));
        let before = match self.last {
            Some(last) => last,
            None => {
                let first = now;
                tokio::time::sleep(Duration::from_millis(300)).await;
                now = cpu(&read("/proc/stat")).0;
                first
            }
        };
        self.last = Some(now);
        let (mem_total, mem_used) = memory(&read("/proc/meminfo"));
        let (disk, disk_total) = rustix::fs::statvfs(data).map_or((0, 0), |s| ((s.f_blocks - s.f_bfree) * s.f_frsize, s.f_blocks * s.f_frsize));
        let mut load = numbers(read("/proc/loadavg"));
        load.truncate(3);
        Host { cpu: percent(before, now), cores, mem_total, mem_used, disk, disk_total, load, uptime: numbers(read("/proc/uptime")).first().copied().unwrap_or(0.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_proc() {
        let (all, cores) = cpu("cpu  10 0 10 70 10 0 0 0 0 0\ncpu0 5 0 5 35 5 0 0 0 0 0\ncpu1 5 0 5 35 5 0 0 0 0 0\nintr 1 2\n");
        assert_eq!((all.idle, all.total, cores), (80, 100, 2));
        assert_eq!(memory("MemTotal:  1000 kB\nMemFree: 1 kB\nMemAvailable:  400 kB\n"), (1000 * 1024, 600 * 1024));
    }

    #[test]
    fn load_is_never_negative() {
        assert_eq!(percent(Cpu { idle: 100, total: 200 }, Cpu { idle: 150, total: 300 }), 50.0);
        assert_eq!(percent(Cpu { idle: 100, total: 200 }, Cpu { idle: 1, total: 2 }), 0.0);
        assert_eq!(percent(Cpu { idle: 1, total: 2 }, Cpu { idle: 1, total: 2 }), 0.0);
    }

    #[tokio::test]
    async fn looks_at_this_machine() {
        let host = Machine::default().look("/").await;
        assert!(host.cores > 0 && host.mem_total > host.mem_used && host.disk_total > host.disk && host.load.len() == 3 && host.uptime > 0.0);
    }
}
