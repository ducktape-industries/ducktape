//! A machine's beat readings: its host's CPU, memory, network and the disk its work folder sits on,
//! read from /proc and statvfs, under the same `node.<name>.*` keys the pods service beat.
use std::path::Path;

const PHYSICAL_INTERFACE_PREFIXES: [&str; 3] = ["en", "eth", "wl"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTimes {
    pub busy: u64,
    pub total: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sample {
    pub cpu: Option<CpuTimes>,
    pub cpus: u64,
    pub memory: Option<(u64, u64)>,
    pub disk: Option<(u64, u64)>,
    pub network: Option<(u64, u64)>,
}

pub fn cpu_times(stat: &str) -> Option<CpuTimes> {
    let line = stat.lines().find(|line| line.starts_with("cpu "))?;
    let fields = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let total: u64 = fields.iter().sum();
    let idle = fields.get(3).copied().unwrap_or(0);
    let iowait = fields.get(4).copied().unwrap_or(0);
    Some(CpuTimes {
        busy: total.saturating_sub(idle + iowait),
        total,
    })
}

pub fn cpus(stat: &str) -> u64 {
    let numbered = |line: &&str| {
        let rest = line.strip_prefix("cpu").unwrap_or("");
        rest.starts_with(|first: char| first.is_ascii_digit())
    };
    stat.lines().filter(numbered).count() as u64
}

pub fn cpu_used_m(before: CpuTimes, after: CpuTimes, cpus: u64) -> Option<u64> {
    let total = after.total.checked_sub(before.total)?;
    let busy = after.busy.checked_sub(before.busy)?;
    if total == 0 {
        return None;
    }
    Some(busy.saturating_mul(cpus * 1000) / total)
}

pub fn memory(meminfo: &str) -> Option<(u64, u64)> {
    let bytes = |name: &str| {
        let line = meminfo.lines().find(|line| line.starts_with(name))?;
        let kib = line.split_whitespace().nth(1)?.parse::<u64>().ok()?;
        Some(kib * 1024)
    };
    let total = bytes("MemTotal:")?;
    let available = bytes("MemAvailable:")?;
    Some((total.saturating_sub(available), total))
}

pub fn network(net_dev: &str) -> Option<(u64, u64)> {
    let mut seen = false;
    let mut received = 0u64;
    let mut sent = 0u64;
    for line in net_dev.lines() {
        let Some((name, counters)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let physical = PHYSICAL_INTERFACE_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix));
        if !physical {
            continue;
        }
        let fields: Vec<u64> = counters
            .split_whitespace()
            .filter_map(|field| field.parse().ok())
            .collect();
        let (Some(rx), Some(tx)) = (fields.first(), fields.get(8)) else {
            continue;
        };
        seen = true;
        received += rx;
        sent += tx;
    }
    seen.then_some((received, sent))
}

pub fn disk(work: &Path) -> Option<(u64, u64)> {
    let stat = rustix::fs::statvfs(work).ok()?;
    let size = stat.f_frsize;
    let total = stat.f_blocks.saturating_mul(size);
    let free = stat.f_bfree.saturating_mul(size);
    Some((total.saturating_sub(free), total))
}

pub fn sample_cpu() -> Option<CpuTimes> {
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    cpu_times(&stat)
}

pub fn sample(work: &Path) -> Sample {
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let net_dev = std::fs::read_to_string("/proc/net/dev").unwrap_or_default();
    Sample {
        cpu: cpu_times(&stat),
        cpus: cpus(&stat),
        memory: memory(&meminfo),
        disk: disk(work),
        network: network(&net_dev),
    }
}

pub fn readings(name: &str, before: Option<CpuTimes>, now: &Sample) -> Vec<(String, u64)> {
    let key = |what: &str| format!("node.{name}.{what}");
    let mut readings = Vec::new();
    let used = before
        .zip(now.cpu)
        .and_then(|(before, after)| cpu_used_m(before, after, now.cpus));
    if let Some(used) = used {
        readings.push((key("cpu_used_m"), used));
    }
    if now.cpus > 0 {
        readings.push((key("cpu_m"), now.cpus * 1000));
    }
    if let Some((used, total)) = now.memory {
        readings.push((key("memory_used"), used));
        readings.push((key("memory"), total));
    }
    if let Some((used, total)) = now.disk {
        readings.push((key("disk_used"), used));
        readings.push((key("disk"), total));
    }
    if let Some((received, sent)) = now.network {
        readings.push((key("network_received"), received));
        readings.push((key("network_sent"), sent));
    }
    readings
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str = "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 50 0 25 400 25 0 0 0 0 0\ncpu1 50 0 25 400 25 0 0 0 0 0\nintr 1 2 3\nctxt 9\n";
    const MEMINFO: &str =
        "MemTotal:       16384 kB\nMemFree:         1024 kB\nMemAvailable:    4096 kB\n";
    const NET_DEV: &str = "Inter-|   Receive                            |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo:     900       9    0    0    0     0          0         0      900       9    0    0    0     0       0          0\n  eno1:    1000      10    0    0    0     0          0         0      2000      20    0    0    0     0       0          0\nwlp2s0:     300       3    0    0    0     0          0         0       400       4    0    0    0     0       0          0\nveth12:   77777       7    0    0    0     0          0         0     77777       7    0    0    0     0       0          0\n";

    fn times(busy: u64, total: u64) -> CpuTimes {
        CpuTimes { busy, total }
    }

    #[test]
    fn cpu_times_count_idle_and_iowait_as_not_busy_and_cpus_count_numbered_lines() {
        assert_eq!(cpu_times(STAT), Some(times(150, 1000)));
        assert_eq!(cpus(STAT), 2);
        assert_eq!(cpu_times("intr 1\n"), None);
    }

    #[test]
    fn cpu_use_is_the_busy_share_of_the_interval_in_millicores_and_nothing_without_one() {
        let before = times(150, 1000);
        let after = times(250, 1200);
        assert_eq!(cpu_used_m(before, after, 2), Some(1000));
        assert_eq!(cpu_used_m(before, before, 2), None);
        assert_eq!(cpu_used_m(after, before, 2), None);
    }

    #[test]
    fn memory_used_is_total_less_available_in_bytes() {
        assert_eq!(memory(MEMINFO), Some(((16384 - 4096) * 1024, 16384 * 1024)));
        assert_eq!(memory("MemTotal: 1 kB\n"), None);
    }

    #[test]
    fn network_sums_physical_interfaces_only() {
        assert_eq!(network(NET_DEV), Some((1300, 2400)));
        assert_eq!(network("    lo: 1 0 0 0 0 0 0 0 1 0 0 0 0 0 0 0\n"), None);
    }

    #[test]
    fn readings_name_each_host_metric_under_the_machine_and_leave_out_what_was_not_read() {
        let now = Sample {
            cpu: Some(times(250, 1200)),
            cpus: 2,
            memory: Some((3, 4)),
            disk: Some((5, 6)),
            network: Some((7, 8)),
        };
        assert_eq!(
            readings("lat1", Some(times(150, 1000)), &now),
            vec![
                ("node.lat1.cpu_used_m".to_owned(), 1000),
                ("node.lat1.cpu_m".to_owned(), 2000),
                ("node.lat1.memory_used".to_owned(), 3),
                ("node.lat1.memory".to_owned(), 4),
                ("node.lat1.disk_used".to_owned(), 5),
                ("node.lat1.disk".to_owned(), 6),
                ("node.lat1.network_received".to_owned(), 7),
                ("node.lat1.network_sent".to_owned(), 8),
            ]
        );
        let only_cpus = Sample {
            cpus: 2,
            ..Sample::default()
        };
        let first = readings("lat1", None, &only_cpus);
        assert_eq!(first, vec![("node.lat1.cpu_m".to_owned(), 2000)]);
    }
}
