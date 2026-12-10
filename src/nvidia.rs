use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Fixed, read-only remote telemetry command (Linux CPU/RAM/Disk/Uptime + optional NVIDIA GPU).
/// Zero user input is ever interpolated here.
pub const REMOTE_GPU_CMD: &str = concat!(
    "LC_ALL=C sh -c '",
    "printf \"===SYS===\\n\"; ",
    "awk \"/^cpu / {print \\$2,\\$3,\\$4,\\$5,\\$6,\\$7,\\$8}\" /proc/stat 2>/dev/null || echo \"0 0 0 1 0 0 0\"; ",
    "cat /proc/loadavg 2>/dev/null || echo \"0 0 0\"; ",
    "nproc 2>/dev/null || grep -c \"^processor\" /proc/cpuinfo 2>/dev/null || echo 1; ",
    "awk \"/^(MemTotal|MemAvailable|MemFree|Buffers|Cached|SwapTotal|SwapFree):/ {print \\$1,\\$2}\" /proc/meminfo 2>/dev/null; ",
    "printf \"===DISK===\\n\"; ",
    "df -P -k / 2>/dev/null | awk \"NR==2 {print \\$2,\\$3,\\$4,\\$5}\"; ",
    "printf \"===UP===\\n\"; ",
    "awk \"{print int(\\$1)}\" /proc/uptime 2>/dev/null || echo 0; ",
    "printf \"===GPU===\\n\"; ",
    "if command -v nvidia-smi >/dev/null 2>&1; then ",
    "nvidia-smi --query-gpu=index,uuid,name,memory.used,memory.total,utilization.gpu,temperature.gpu,power.draw,power.limit --format=csv,noheader,nounits 2>/dev/null || true; ",
    "printf \"===APPS===\\n\"; ",
    "APPS=$(nvidia-smi --query-compute-apps=gpu_uuid,pid,process_name,used_memory --format=csv,noheader,nounits 2>/dev/null || true); ",
    "printf \"%s\\n\" \"$APPS\"; ",
    "printf \"===PS===\\n\"; ",
    "PIDS=$(printf \"%s\\n\" \"$APPS\" | awk -F\",\" \"{gsub(/ /,\\\"\\\",\\$2); if(\\$2 ~ /^[0-9]+$/) printf \\\"%s,\\\", \\$2}\" | sed \"s/,$//\"); ",
    "if [ -n \"$PIDS\" ]; then ps -o pid=,user:32=,comm=,args= -p \"$PIDS\" 2>/dev/null || true; fi; ",
    "fi'"
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostStatus {
    Ok,
    Connecting,
    Offline,
    AuthError,
    HostKeyError,
    NoGpu,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuProcess {
    pub pid: u32,
    pub user: String,
    pub process_name: String,
    pub short_cmd: String,
    pub full_args: String,
    pub used_memory_mib: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuInfo {
    pub index: u32,
    pub uuid: String,
    pub name: String,
    pub short_name: String,
    pub memory_used_mib: u64,
    pub memory_total_mib: u64,
    pub utilization_gpu: Option<u32>,
    pub temperature_c: Option<u32>,
    pub power_draw_w: Option<f32>,
    pub power_limit_w: Option<f32>,
    pub processes: Vec<GpuProcess>,
}

impl GpuInfo {
    pub fn is_free(&self) -> bool {
        self.processes.is_empty()
            && self.memory_used_mib < 512
            && self.utilization_gpu.unwrap_or(0) < 10
    }

    pub fn vram_ratio(&self) -> f64 {
        if self.memory_total_mib == 0 {
            0.0
        } else {
            (self.memory_used_mib as f64 / self.memory_total_mib as f64).clamp(0.0, 1.0)
        }
    }

    pub fn occupiers_summary(&self) -> String {
        if self.processes.is_empty() {
            if self.is_free() {
                return "FREE".to_string();
            }
            return "active (no compute PID)".to_string();
        }
        let mut seen = Vec::new();
        for p in &self.processes {
            let tag =
                if p.short_cmd.is_empty() || p.short_cmd == "python" || p.short_cmd == "python3" {
                    p.user.clone()
                } else {
                    format!("{} ({})", p.user, p.short_cmd)
                };
            if !seen.contains(&tag) {
                seen.push(tag);
            }
        }
        if seen.len() <= 2 {
            seen.join(", ")
        } else {
            format!("{}, +{}", seen[0], seen.len() - 1)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemMetrics {
    pub cpu_cores: u32,
    pub cpu_pct: f32,
    pub cpu_total_jiffies: u64,
    pub cpu_idle_jiffies: u64,
    pub load_1m: f32,
    pub load_5m: f32,
    pub load_15m: f32,
    pub mem_used_mib: u64,
    pub mem_total_mib: u64,
    pub swap_used_mib: u64,
    pub swap_total_mib: u64,
    pub disk_used_gib: u64,
    pub disk_total_gib: u64,
    pub disk_pct: u32,
    pub uptime_secs: u64,
}

impl SystemMetrics {
    pub fn apply_cpu_delta(&mut self, prev: &SystemMetrics) {
        let dt = self
            .cpu_total_jiffies
            .saturating_sub(prev.cpu_total_jiffies);
        let di = self.cpu_idle_jiffies.saturating_sub(prev.cpu_idle_jiffies);
        if dt > 0 {
            let busy = dt.saturating_sub(di);
            self.cpu_pct = ((busy as f64 / dt as f64) * 100.0).clamp(0.0, 100.0) as f32;
        } else {
            self.cpu_pct = prev.cpu_pct;
        }
    }

    pub fn mem_ratio(&self) -> f64 {
        if self.mem_total_mib == 0 {
            0.0
        } else {
            (self.mem_used_mib as f64 / self.mem_total_mib as f64).clamp(0.0, 1.0)
        }
    }

    pub fn mem_pct(&self) -> u32 {
        (self.mem_ratio() * 100.0).round() as u32
    }

    pub fn disk_ratio(&self) -> f64 {
        if self.disk_total_gib == 0 {
            (self.disk_pct as f64 / 100.0).clamp(0.0, 1.0)
        } else {
            (self.disk_used_gib as f64 / self.disk_total_gib as f64).clamp(0.0, 1.0)
        }
    }

    pub fn swap_ratio(&self) -> f64 {
        if self.swap_total_mib == 0 {
            0.0
        } else {
            (self.swap_used_mib as f64 / self.swap_total_mib as f64).clamp(0.0, 1.0)
        }
    }

    pub fn uptime_compact(&self) -> String {
        let mins = self.uptime_secs / 60;
        let hours = mins / 60;
        let days = hours / 24;
        if days > 0 {
            format!("{}d {}h", days, hours % 24)
        } else if hours > 0 {
            format!("{}h {}m", hours, mins % 60)
        } else {
            format!("{}m", mins)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostGpuSnapshot {
    pub host: String,
    pub status: HostStatus,
    pub gpus: Vec<GpuInfo>,
    #[serde(default)]
    pub sys: Option<SystemMetrics>,
    pub latency_ms: u64,
    pub fetched_at_epoch: i64,
    pub error: Option<String>,
}

impl HostGpuSnapshot {
    pub fn free_gpu_count(&self) -> usize {
        self.gpus.iter().filter(|g| g.is_free()).count()
    }
}

fn parse_opt_u64(s: &str) -> Option<u64> {
    let t = s.trim();
    if t.is_empty() || t.starts_with('[') || t.eq_ignore_ascii_case("n/a") {
        return None;
    }
    t.parse::<u64>()
        .ok()
        .or_else(|| t.parse::<f64>().ok().map(|v| v.round() as u64))
}

fn parse_opt_u32(s: &str) -> Option<u32> {
    parse_opt_u64(s).and_then(|v| u32::try_from(v).ok())
}

fn parse_opt_f32(s: &str) -> Option<f32> {
    let t = s.trim();
    if t.is_empty() || t.starts_with('[') || t.eq_ignore_ascii_case("n/a") {
        return None;
    }
    t.parse::<f32>().ok()
}

pub fn shorten_gpu_name(name: &str) -> String {
    let mut s = name.trim().to_string();
    for prefix in ["NVIDIA ", "GeForce ", "Tesla "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
        }
    }
    s = s
        .replace(" Max-Q Workstation Edition", "")
        .replace(" Workstation Edition", "")
        .replace("-SXM4-", " ")
        .replace("-SXM5-", " ")
        .replace("-PCIE-", " ")
        .replace(" HBM3", "");
    s.trim().to_string()
}

fn extract_user_from_path(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/home/")?;
    let user = rest.split('/').next()?;
    if !user.is_empty() {
        Some(user.to_string())
    } else {
        None
    }
}

fn extract_short_cmd(process_name: &str, full_args: &str) -> String {
    // Prefer conda/venv environment name if present (e.g. /envs/ml-env/bin/python -> ml-env)
    for source in [process_name, full_args] {
        if let Some(pos) = source.find("/envs/") {
            let after = &source[pos + 6..];
            if let Some(env_name) = after.split('/').next()
                && !env_name.is_empty()
            {
                return env_name.to_string();
            }
        }
    }

    // If python with `-m <module>` or a `.py` script argument, show short name
    let base = process_name
        .rsplit('/')
        .next()
        .unwrap_or(process_name)
        .trim();
    if base.starts_with("python") {
        let mut iter = full_args.split_whitespace().skip(1);
        while let Some(tok) = iter.next() {
            if tok == "-m" {
                if let Some(module) = iter.next() {
                    let short = module.rsplit('.').next().unwrap_or(module);
                    if !short.is_empty() {
                        return short.to_string();
                    }
                }
                continue;
            }
            if tok.starts_with('-') {
                continue;
            }
            if tok.ends_with(".py") {
                return tok.rsplit('/').next().unwrap_or(tok).to_string();
            }
            if tok.to_ascii_lowercase().contains("vllm") {
                return "vllm".to_string();
            }
            break;
        }
    }

    base.to_string()
}

fn parse_sys_metrics(
    sys_section: &[&str],
    disk_section: &[&str],
    up_section: &[&str],
) -> Option<SystemMetrics> {
    if sys_section.len() < 3 {
        return None;
    }

    let jiffies: Vec<u64> = sys_section[0]
        .split_whitespace()
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    let cpu_total_jiffies: u64 = jiffies.iter().sum();
    let idle = jiffies.get(3).copied().unwrap_or(0);
    let iowait = jiffies.get(4).copied().unwrap_or(0);
    let cpu_idle_jiffies = idle.saturating_add(iowait);

    let loads: Vec<f32> = sys_section[1]
        .split_whitespace()
        .take(3)
        .filter_map(|s| s.parse::<f32>().ok())
        .collect();
    let load_1m = loads.first().copied().unwrap_or(0.0);
    let load_5m = loads.get(1).copied().unwrap_or(0.0);
    let load_15m = loads.get(2).copied().unwrap_or(0.0);

    let cpu_cores = sys_section[2]
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|&c| c > 0)
        .unwrap_or(1);

    let mut mem_total_kib: u64 = 0;
    let mut mem_avail_kib: Option<u64> = None;
    let mut mem_free_kib: u64 = 0;
    let mut buffers_kib: u64 = 0;
    let mut cached_kib: u64 = 0;
    let mut swap_total_kib: u64 = 0;
    let mut swap_free_kib: u64 = 0;

    for line in &sys_section[3..] {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let Some(val) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        match key {
            "MemTotal:" => mem_total_kib = val,
            "MemAvailable:" => mem_avail_kib = Some(val),
            "MemFree:" => mem_free_kib = val,
            "Buffers:" => buffers_kib = val,
            "Cached:" => cached_kib = val,
            "SwapTotal:" => swap_total_kib = val,
            "SwapFree:" => swap_free_kib = val,
            _ => {}
        }
    }

    if mem_total_kib == 0 && cpu_total_jiffies == 0 {
        return None;
    }

    let avail_kib = mem_avail_kib.unwrap_or_else(|| {
        mem_free_kib
            .saturating_add(buffers_kib)
            .saturating_add(cached_kib)
    });
    let mem_used_kib = mem_total_kib.saturating_sub(avail_kib);
    let swap_used_kib = swap_total_kib.saturating_sub(swap_free_kib);

    let mut disk_total_gib: u64 = 0;
    let mut disk_used_gib: u64 = 0;
    let mut disk_pct: u32 = 0;
    if let Some(dline) = disk_section.first() {
        let cols: Vec<&str> = dline.split_whitespace().collect();
        if cols.len() >= 4 {
            let total_k = cols[0].parse::<u64>().unwrap_or(0);
            let used_k = cols[1].parse::<u64>().unwrap_or(0);
            disk_total_gib = (total_k + 524_288) / 1_048_576;
            disk_used_gib = (used_k + 524_288) / 1_048_576;
            disk_pct = cols[3]
                .trim_end_matches('%')
                .parse::<u32>()
                .unwrap_or_else(|_| {
                    if total_k > 0 {
                        ((used_k as f64 / total_k as f64) * 100.0).round() as u32
                    } else {
                        0
                    }
                });
        }
    }

    let uptime_secs = up_section
        .first()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);

    let cpu_pct = ((load_1m / cpu_cores as f32) * 100.0).clamp(0.0, 100.0);

    Some(SystemMetrics {
        cpu_cores,
        cpu_pct,
        cpu_total_jiffies,
        cpu_idle_jiffies,
        load_1m,
        load_5m,
        load_15m,
        mem_used_mib: mem_used_kib / 1024,
        mem_total_mib: mem_total_kib / 1024,
        swap_used_mib: swap_used_kib / 1024,
        swap_total_mib: swap_total_kib / 1024,
        disk_used_gib,
        disk_total_gib,
        disk_pct,
        uptime_secs,
    })
}

pub fn parse_full_telemetry(raw: &str) -> (Vec<GpuInfo>, Option<SystemMetrics>) {
    let mut sys_section = Vec::new();
    let mut disk_section = Vec::new();
    let mut up_section = Vec::new();
    let mut gpu_section = Vec::new();
    let mut apps_section = Vec::new();
    let mut ps_section = Vec::new();

    enum Section {
        Gpus,
        Sys,
        Disk,
        Up,
        Apps,
        Ps,
    }
    let mut section = Section::Gpus;
    for line in raw.lines() {
        let trimmed = line.trim();
        match trimmed {
            "===SYS===" => {
                section = Section::Sys;
                continue;
            }
            "===DISK===" => {
                section = Section::Disk;
                continue;
            }
            "===UP===" => {
                section = Section::Up;
                continue;
            }
            "===GPU===" => {
                section = Section::Gpus;
                continue;
            }
            "===APPS===" => {
                section = Section::Apps;
                continue;
            }
            "===PS===" => {
                section = Section::Ps;
                continue;
            }
            "" => continue,
            _ => {}
        }
        match section {
            Section::Sys => sys_section.push(trimmed),
            Section::Disk => disk_section.push(trimmed),
            Section::Up => up_section.push(trimmed),
            Section::Gpus => gpu_section.push(trimmed),
            Section::Apps => apps_section.push(trimmed),
            Section::Ps => ps_section.push(trimmed),
        }
    }

    let sys = parse_sys_metrics(&sys_section, &disk_section, &up_section);
    let gpus = parse_gpu_sections(&gpu_section, &apps_section, &ps_section);
    (gpus, sys)
}

#[cfg(test)]
pub fn parse_telemetry(raw: &str) -> Vec<GpuInfo> {
    parse_full_telemetry(raw).0
}

fn parse_gpu_sections(
    gpu_section: &[&str],
    apps_section: &[&str],
    ps_section: &[&str],
) -> Vec<GpuInfo> {
    // Parse ps lines: "<pid> <user> <comm> <args...>"
    let mut ps_map: HashMap<u32, (String, String, String)> = HashMap::new();
    for line in ps_section {
        let mut parts = line.split_whitespace();
        let Some(pid_str) = parts.next() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        let Some(user) = parts.next() else { continue };
        let Some(comm) = parts.next() else { continue };
        let args: String = parts.collect::<Vec<_>>().join(" ");
        ps_map.insert(pid, (user.to_string(), comm.to_string(), args));
    }

    // Parse GPU rows
    let mut gpus: Vec<GpuInfo> = Vec::new();
    let mut uuid_to_idx: HashMap<String, usize> = HashMap::new();

    for line in gpu_section {
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() < 7 {
            continue;
        }
        let Ok(index) = cols[0].parse::<u32>() else {
            continue;
        };
        let uuid = cols[1].to_string();
        let name = cols[2].to_string();
        let memory_used_mib = parse_opt_u64(cols[3]).unwrap_or(0);
        let memory_total_mib = parse_opt_u64(cols[4]).unwrap_or(0);
        let utilization_gpu = parse_opt_u32(cols[5]);
        let temperature_c = parse_opt_u32(cols[6]);
        let power_draw_w = cols.get(7).and_then(|s| parse_opt_f32(s));
        let power_limit_w = cols.get(8).and_then(|s| parse_opt_f32(s));

        let pos = gpus.len();
        uuid_to_idx.insert(uuid.clone(), pos);
        gpus.push(GpuInfo {
            index,
            uuid,
            short_name: shorten_gpu_name(&name),
            name,
            memory_used_mib,
            memory_total_mib,
            utilization_gpu,
            temperature_c,
            power_draw_w,
            power_limit_w,
            processes: Vec::new(),
        });
    }

    // Attach compute apps
    for line in apps_section {
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() < 4 {
            continue;
        }
        let gpu_uuid = cols[0];
        let Ok(pid) = cols[1].parse::<u32>() else {
            continue;
        };
        let process_name = cols[2].to_string();
        let used_memory_mib = parse_opt_u64(cols[3]);

        let (user, full_args) = if let Some((u, _comm, args)) = ps_map.get(&pid) {
            (u.clone(), args.clone())
        } else if let Some(u) = extract_user_from_path(&process_name) {
            (u, process_name.clone())
        } else {
            (format!("pid:{}", pid), process_name.clone())
        };

        let short_cmd = extract_short_cmd(&process_name, &full_args);
        if let Some(&idx) = uuid_to_idx.get(gpu_uuid) {
            gpus[idx].processes.push(GpuProcess {
                pid,
                user,
                process_name,
                short_cmd,
                full_args,
                used_memory_mib,
            });
        }
    }

    gpus.sort_by_key(|g| g.index);
    gpus
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sample_gpu_output() {
        let sample = "\
0, GPU-1a67, NVIDIA RTX PRO 6000 Blackwell Max-Q Workstation Edition, 2, 97887, 0, 30, 18.04, 300.00
1, GPU-da80, NVIDIA RTX PRO 6000 Blackwell Max-Q Workstation Edition, 84410, 97887, 100, 79, 299.99, 300.00
===APPS===
GPU-da80, 1631125, VLLM::EngineCore, 84400
===PS===
1631125 alice VLLM::EngineCore VLLM::EngineCore
";
        let gpus = parse_telemetry(sample);
        assert_eq!(gpus.len(), 2);
        assert!(gpus[0].is_free());
        assert_eq!(gpus[0].short_name, "RTX PRO 6000 Blackwell");
        assert!(!gpus[1].is_free());
        assert_eq!(gpus[1].processes.len(), 1);
        assert_eq!(gpus[1].processes[0].user, "alice");
        assert_eq!(gpus[1].occupiers_summary(), "alice (VLLM::EngineCore)");
    }

    #[test]
    fn extracts_conda_env_name() {
        assert_eq!(
            extract_short_cmd("/home/alice/miniconda3/envs/ml-env/bin/python", ""),
            "ml-env"
        );
    }

    #[test]
    fn parses_system_metrics_and_cpu_delta() {
        let sample = "\
===SYS===
1000 0 500 8500 0 0 0
1.20 1.00 0.80 1/200 1234
4
MemTotal: 16777216
MemAvailable: 8388608
SwapTotal: 4194304
SwapFree: 3145728
===DISK===
104857600 52428800 52428800 50%
===UP===
90061
===GPU===
";
        let (gpus, sys) = parse_full_telemetry(sample);
        assert!(gpus.is_empty());
        let s1 = sys.expect("sys parsed");
        assert_eq!(s1.cpu_cores, 4);
        assert_eq!(s1.mem_total_mib, 16384);
        assert_eq!(s1.mem_used_mib, 8192);
        assert_eq!(s1.mem_pct(), 50);
        assert_eq!(s1.disk_total_gib, 100);
        assert_eq!(s1.disk_used_gib, 50);
        assert_eq!(s1.disk_pct, 50);
        assert_eq!(s1.swap_used_mib, 1024);
        assert_eq!(s1.uptime_compact(), "1d 1h");

        let mut s2 = s1.clone();
        s2.cpu_total_jiffies += 1000;
        s2.cpu_idle_jiffies += 250;
        s2.apply_cpu_delta(&s1);
        assert!((s2.cpu_pct - 75.0).abs() < 0.1, "cpu_pct={}", s2.cpu_pct);
    }
}
