//! System metrics collector: reads real `/proc` data on Linux and falls back to a deterministic
//! simulated sampler on other platforms or headless tests.

use std::collections::{HashMap, VecDeque};

/// One system-wide telemetry sample.
#[derive(Clone, Debug)]
pub struct Sample {
    pub cpu_pct: f32,
    pub mem_pct: f32,
    pub mem_used_mb: u64,
    pub mem_total_mb: u64,
    pub swap_used_mb: u64,
    pub swap_total_mb: u64,
    pub net_rx_kbs: f32,
    pub net_tx_kbs: f32,
    pub load_avg: [f32; 3],
    pub uptime_secs: u64,
    pub per_core: Vec<f32>,
}

/// One OS process entry.
#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub state: char,
    pub cpu_pct: f32,
    pub rss_kb: u64,
    pub threads: u32,
    pub cmdline: String,
}

/// One mounted filesystem / disk summary.
#[derive(Clone, Debug)]
pub struct DiskInfo {
    pub device: String,
    pub mount: String,
    pub fs_type: String,
    pub read_ops: u64,
    pub write_ops: u64,
}

#[derive(Copy, Clone, Default)]
pub(crate) struct CpuTimes {
    pub(crate) busy: u64,
    pub(crate) total: u64,
}

/// Stateful sampler tracking deltas between ticks (CPU jiffies, network bytes, process CPU).
pub struct Sampler {
    pub history: VecDeque<Sample>,
    pub processes: Vec<ProcInfo>,
    pub disks: Vec<DiskInfo>,
    pub is_live_proc: bool,
    tick: u64,
    prev_cpu: Option<CpuTimes>,
    prev_cores: Vec<CpuTimes>,
    prev_net: Option<(u64, u64)>,
    prev_proc_ticks: HashMap<u32, u64>,
    prev_total_jiffies: u64,
}

const HISTORY_LEN: usize = 60;

impl Sampler {
    pub fn new() -> Sampler {
        let is_live_proc = cfg!(target_os = "linux") && std::path::Path::new("/proc/stat").exists();
        let mut s = Sampler {
            history: VecDeque::with_capacity(HISTORY_LEN + 1),
            processes: vec![],
            disks: vec![],
            is_live_proc,
            tick: 0,
            prev_cpu: None,
            prev_cores: vec![],
            prev_net: None,
            prev_proc_ticks: HashMap::new(),
            prev_total_jiffies: 0,
        };
        // Take two initial samples so deltas (CPU%, net KB/s) are meaningful immediately.
        s.poll(1.0);
        s.poll(1.0);
        s
    }

    pub fn latest(&self) -> Option<&Sample> {
        self.history.back()
    }

    pub fn poll(&mut self, dt_secs: f32) {
        self.tick += 1;
        let sample = if self.is_live_proc {
            self.poll_linux(dt_secs.max(0.1))
        } else {
            self.poll_simulated()
        };
        if self.history.len() >= HISTORY_LEN {
            self.history.pop_front();
        }
        self.history.push_back(sample);
    }

    fn poll_linux(&mut self, dt_secs: f32) -> Sample {
        let (agg, cores) = read_proc_stat().unwrap_or_default();
        let cpu_pct = delta_pct(self.prev_cpu, agg);
        let delta_total = self
            .prev_cpu
            .map_or(1, |p| agg.total.saturating_sub(p.total).max(1));
        self.prev_cpu = Some(agg);

        let per_core: Vec<f32> = cores
            .iter()
            .enumerate()
            .map(|(i, &cur)| delta_pct(self.prev_cores.get(i).copied(), cur))
            .collect();
        self.prev_cores = cores;

        let (mem_total_mb, mem_used_mb, swap_total_mb, swap_used_mb) =
            read_meminfo().unwrap_or((1024, 256, 0, 0));
        let mem_pct = if mem_total_mb > 0 {
            (mem_used_mb as f32 / mem_total_mb as f32) * 100.0
        } else {
            0.0
        };

        let (rx, tx) = read_net_dev().unwrap_or((0, 0));
        let (net_rx_kbs, net_tx_kbs) = match self.prev_net {
            Some((prx, ptx)) => (
                rx.saturating_sub(prx) as f32 / 1024.0 / dt_secs,
                tx.saturating_sub(ptx) as f32 / 1024.0 / dt_secs,
            ),
            None => (0.0, 0.0),
        };
        self.prev_net = Some((rx, tx));

        let load_avg = read_loadavg().unwrap_or([0.0; 3]);
        let uptime_secs = read_uptime().unwrap_or(0);

        let (procs, new_ticks) = read_processes(&self.prev_proc_ticks, delta_total);
        self.processes = procs;
        self.prev_proc_ticks = new_ticks;
        self.prev_total_jiffies = agg.total;
        self.disks = read_disks();

        Sample {
            cpu_pct,
            mem_pct,
            mem_used_mb,
            mem_total_mb,
            swap_used_mb,
            swap_total_mb,
            net_rx_kbs,
            net_tx_kbs,
            load_avg,
            uptime_secs,
            per_core,
        }
    }

    fn poll_simulated(&mut self) -> Sample {
        let t = self.tick as f32 * 0.28;
        let cpu_pct = (28.0 + 18.0 * t.sin() + 9.0 * (t * 2.3).cos()).clamp(3.0, 96.0);
        let mem_total_mb = 16_384u64;
        let mem_used_mb = (6_400.0 + 700.0 * (t * 0.4).sin()) as u64;
        let mem_pct = mem_used_mb as f32 / mem_total_mb as f32 * 100.0;
        let per_core = (0..4)
            .map(|c| (cpu_pct + ((t + c as f32 * 1.1).sin() * 14.0)).clamp(1.0, 99.0))
            .collect();
        let net_rx_kbs = (120.0 + 95.0 * (t * 1.3).sin().abs()).max(1.0);
        let net_tx_kbs = (45.0 + 35.0 * (t * 0.9).cos().abs()).max(0.5);

        self.processes = simulated_processes(self.tick);
        self.disks = vec![
            DiskInfo {
                device: "/dev/nvme0n1p1".into(),
                mount: "/".into(),
                fs_type: "ext4".into(),
                read_ops: 14_200 + self.tick * 7,
                write_ops: 8_910 + self.tick * 4,
            },
            DiskInfo {
                device: "/dev/nvme0n1p2".into(),
                mount: "/home".into(),
                fs_type: "ext4".into(),
                read_ops: 4_120 + self.tick * 2,
                write_ops: 1_840 + self.tick,
            },
        ];

        Sample {
            cpu_pct,
            mem_pct,
            mem_used_mb,
            mem_total_mb,
            swap_used_mb: 128,
            swap_total_mb: 4096,
            net_rx_kbs,
            net_tx_kbs,
            load_avg: [cpu_pct / 40.0, cpu_pct / 45.0, 0.52],
            uptime_secs: 14_400 + self.tick,
            per_core,
        }
    }
}

fn delta_pct(prev: Option<CpuTimes>, cur: CpuTimes) -> f32 {
    let Some(p) = prev else { return 0.0 };
    let dt = cur.total.saturating_sub(p.total);
    if dt == 0 {
        return 0.0;
    }
    let db = cur.busy.saturating_sub(p.busy);
    ((db as f64 / dt as f64) * 100.0).clamp(0.0, 100.0) as f32
}

pub fn parse_cpu_line(line: &str) -> Option<CpuTimes> {
    let mut it = line.split_whitespace();
    let _label = it.next()?;
    let nums: Vec<u64> = it.filter_map(|s| s.parse().ok()).collect();
    if nums.len() < 4 {
        return None;
    }
    let idle = nums[3].saturating_add(nums.get(4).copied().unwrap_or(0));
    let total: u64 = nums.iter().copied().sum();
    Some(CpuTimes {
        busy: total.saturating_sub(idle),
        total,
    })
}

fn read_proc_stat() -> Option<(CpuTimes, Vec<CpuTimes>)> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    let mut agg = None;
    let mut cores = vec![];
    for line in text.lines() {
        if line.starts_with("cpu ") {
            agg = parse_cpu_line(line);
        } else if line.starts_with("cpu") && line.as_bytes().get(3).is_some_and(u8::is_ascii_digit)
        {
            if let Some(c) = parse_cpu_line(line) {
                cores.push(c);
            }
        }
    }
    Some((agg?, cores))
}

pub fn parse_meminfo(text: &str) -> (u64, u64, u64, u64) {
    let mut vals: HashMap<&str, u64> = HashMap::new();
    for line in text.lines() {
        if let Some((k, rest)) = line.split_once(':') {
            if let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse().ok()) {
                vals.insert(k.trim(), kb);
            }
        }
    }
    let total = vals.get("MemTotal").copied().unwrap_or(0);
    let avail = vals
        .get("MemAvailable")
        .copied()
        .unwrap_or_else(|| vals.get("MemFree").copied().unwrap_or(0));
    let used = total.saturating_sub(avail);
    let stotal = vals.get("SwapTotal").copied().unwrap_or(0);
    let sfree = vals.get("SwapFree").copied().unwrap_or(0);
    let sused = stotal.saturating_sub(sfree);
    (total / 1024, used / 1024, stotal / 1024, sused / 1024)
}

fn read_meminfo() -> Option<(u64, u64, u64, u64)> {
    Some(parse_meminfo(&std::fs::read_to_string("/proc/meminfo").ok()?))
}

fn read_net_dev() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/net/dev").ok()?;
    let (mut rx, mut tx) = (0u64, 0u64);
    for line in text.lines().skip(2) {
        let Some((iface, rest)) = line.split_once(':') else {
            continue;
        };
        if iface.trim() == "lo" {
            continue;
        }
        let nums: Vec<u64> = rest.split_whitespace().filter_map(|s| s.parse().ok()).collect();
        if nums.len() >= 9 {
            rx = rx.saturating_add(nums[0]);
            tx = tx.saturating_add(nums[8]);
        }
    }
    Some((rx, tx))
}

fn read_loadavg() -> Option<[f32; 3]> {
    let text = std::fs::read_to_string("/proc/loadavg").ok()?;
    let mut it = text.split_whitespace();
    Some([
        it.next()?.parse().ok()?,
        it.next()?.parse().ok()?,
        it.next()?.parse().ok()?,
    ])
}

fn read_uptime() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/uptime").ok()?;
    let secs: f64 = text.split_whitespace().next()?.parse().ok()?;
    Some(secs.max(0.0) as u64)
}

/// Parse `/proc/<pid>/stat` safely even when `comm` contains spaces or parentheses.
pub fn parse_proc_stat(stat: &str) -> Option<(u32, String, char, u32, u64, u32, u64)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    if close <= open {
        return None;
    }
    let pid: u32 = stat[..open].trim().parse().ok()?;
    let name = stat[open + 1..close].to_string();
    let fields: Vec<&str> = stat[close + 1..].split_whitespace().collect();
    if fields.len() < 22 {
        return None;
    }
    let state = fields[0].chars().next().unwrap_or('?');
    let ppid: u32 = fields[1].parse().ok()?;
    let utime: u64 = fields[11].parse().ok()?;
    let stime: u64 = fields[12].parse().ok()?;
    let threads: u32 = fields[17].parse().unwrap_or(1);
    let rss_pages: u64 = fields[21].parse().unwrap_or(0);
    Some((pid, name, state, ppid, utime.saturating_add(stime), threads, rss_pages * 4))
}

fn read_processes(
    prev_ticks: &HashMap<u32, u64>,
    delta_total: u64,
) -> (Vec<ProcInfo>, HashMap<u32, u64>) {
    let mut out = vec![];
    let mut next_ticks = HashMap::new();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return (out, next_ticks);
    };
    for ent in rd.flatten() {
        let fname = ent.file_name();
        let Some(s) = fname.to_str() else { continue };
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let stat_path = ent.path().join("stat");
        let Ok(stat) = std::fs::read_to_string(&stat_path) else {
            continue;
        };
        let Some((pid, name, state, ppid, ticks, threads, rss_kb)) = parse_proc_stat(&stat) else {
            continue;
        };
        let cpu_pct = prev_ticks.get(&pid).map_or(0.0, |&prev| {
            let dt = ticks.saturating_sub(prev);
            ((dt as f64 / delta_total as f64) * 100.0).clamp(0.0, 999.9) as f32
        });
        next_ticks.insert(pid, ticks);
        let cmdline = std::fs::read(ent.path().join("cmdline"))
            .ok()
            .map(|b| {
                String::from_utf8_lossy(&b)
                    .replace('\0', " ")
                    .trim()
                    .to_string()
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("[{name}]"));
        out.push(ProcInfo {
            pid,
            ppid,
            name,
            state,
            cpu_pct,
            rss_kb,
            threads,
            cmdline,
        });
    }
    (out, next_ticks)
}

fn read_disks() -> Vec<DiskInfo> {
    let mut io: HashMap<String, (u64, u64)> = HashMap::new();
    if let Ok(ds) = std::fs::read_to_string("/proc/diskstats") {
        for line in ds.lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() >= 8 {
                let r: u64 = f[3].parse().unwrap_or(0);
                let w: u64 = f[7].parse().unwrap_or(0);
                io.insert(f[2].to_string(), (r, w));
            }
        }
    }
    let mut out = vec![];
    if let Ok(mounts) = std::fs::read_to_string("/proc/mounts") {
        for line in mounts.lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() >= 3 && f[0].starts_with("/dev/") {
                let short = f[0].trim_start_matches("/dev/");
                let (read_ops, write_ops) = io.get(short).copied().unwrap_or((0, 0));
                out.push(DiskInfo {
                    device: f[0].to_string(),
                    mount: f[1].to_string(),
                    fs_type: f[2].to_string(),
                    read_ops,
                    write_ops,
                });
            }
        }
    }
    out
}

fn simulated_processes(tick: u64) -> Vec<ProcInfo> {
    let base = [
        (1, 0, "init", 'S', 0.1, 12_400, 1, "/sbin/init"),
        (100, 1, "systemd-journald", 'S', 0.4, 34_200, 2, "/lib/systemd/systemd-journald"),
        (210, 1, "sshd", 'S', 0.2, 9_800, 1, "/usr/sbin/sshd -D"),
        (340, 1, "compositor", 'R', 8.4, 182_000, 6, "/usr/bin/compositor --wayland"),
        (412, 340, "rungui-monitor", 'R', 2.6, 28_500, 3, "target/debug/examples/activity_monitor"),
        (510, 210, "bash", 'S', 0.0, 5_100, 1, "-bash"),
        (518, 510, "rustc", 'R', 24.5, 640_000, 8, "rustc --edition=2024 src/lib.rs"),
        (602, 1, "postgres", 'S', 1.8, 210_000, 5, "/usr/lib/postgresql/bin/postgres"),
        (609, 602, "postgres: worker", 'S', 1.1, 95_000, 2, "postgres: bgwriter"),
    ];
    base.iter()
        .map(|&(pid, ppid, name, state, cpu, rss, threads, cmd)| {
            let jitter = ((tick.wrapping_mul(17).wrapping_add(u64::from(pid))) % 15) as f32 * 0.2;
            ProcInfo {
                pid,
                ppid,
                name: name.into(),
                state,
                cpu_pct: (cpu + jitter).min(99.9),
                rss_kb: rss + (tick % 64) * 16,
                threads,
                cmdline: cmd.into(),
            }
        })
        .collect()
}

pub fn format_kb(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.2} GiB", kb as f64 / (1024.0 * 1024.0))
    } else if kb >= 1024 {
        format!("{:.1} MiB", kb as f64 / 1024.0)
    } else {
        format!("{kb} KiB")
    }
}

pub fn format_uptime(secs: u64) -> String {
    let d = secs / 86_400;
    let h = (secs % 86_400) / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if d > 0 {
        format!("{d}d {h:02}:{m:02}:{s:02}")
    } else {
        format!("{h:02}:{m:02}:{s:02}")
    }
}
