use crate::config::{AppConfig, LayoutMode, read_ui_tab_state, record_ui_tab_state};
use crate::daemon::send_request;
use crate::ipc::{DaemonMeta, IpcRequest, IpcResponse};
use crate::nvidia::{GpuInfo, GpuProcess, HostGpuSnapshot, HostStatus, SystemMetrics};
use crate::ssh_config::{
    AddSshHostRequest, SshHostEntry, add_ssh_host, audit_ssh_security, discover_ssh_hosts,
    scan_host_key, validate_host_alias, validate_identity_file, validate_port, validate_proxy_jump,
};
use anyhow::Result;
use chrono::Local;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorView {
    Gpu,
    System,
}

impl MonitorView {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "sys" | "system" => Self::System,
            _ => Self::Gpu,
        }
    }

    pub fn as_tab(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::System => "sys",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusZone {
    Search,
    Grid,
}

impl FocusZone {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "grid" => Self::Grid,
            _ => Self::Search,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Grid => "grid",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NavOutcome {
    FocusSearch,
    SelectHost(String),
    Noop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavDir {
    Up,
    Down,
    Left,
    Right,
}

impl NavDir {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "up" | "u" => Some(Self::Up),
            "down" | "d" => Some(Self::Down),
            "left" | "l" => Some(Self::Left),
            "right" | "r" => Some(Self::Right),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HalfSlot {
    Empty,
    Four(usize),
    Two(usize, Option<usize>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PackedRow {
    Full(usize),
    Split { left: HalfSlot, right: HalfSlot },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PlacedCard {
    host: String,
    snap_idx: usize,
    row: usize,
    row_uid: String,
    col: usize,
    colspan: usize,
}

impl PlacedCard {
    fn center_x(&self) -> f64 {
        self.col as f64 + (self.colspan as f64) / 2.0
    }
}

fn fmt_gib(mib: u64) -> String {
    format!("{:.1}", mib as f64 / 1024.0)
}

fn fmt_gib_compact(mib: u64) -> String {
    let gib = mib as f64 / 1024.0;
    if gib < 0.05 {
        "0G".to_string()
    } else if gib < 10.0 {
        format!("{:.1}G", gib)
    } else {
        format!("{:.0}G", gib)
    }
}

fn fmt_vram_pair(used_mib: u64, total_mib: u64) -> String {
    let used_g = used_mib as f64 / 1024.0;
    let total_g = (total_mib as f64 / 1024.0).round() as u64;
    if used_g < 0.05 {
        format!("0/{}G", total_g)
    } else if used_g < 10.0 {
        format!("{:.1}/{}G", used_g, total_g)
    } else {
        format!("{:.0}/{}G", used_g, total_g)
    }
}

fn fmt_gib_or_tib(gib: u64) -> String {
    if gib >= 1024 {
        format!("{:.1}T", gib as f64 / 1024.0)
    } else {
        format!("{}G", gib)
    }
}

fn fmt_disk_pair(used_gib: u64, total_gib: u64) -> String {
    if total_gib >= 1024 {
        format!(
            "{:.1}/{:.1}T",
            used_gib as f64 / 1024.0,
            total_gib as f64 / 1024.0
        )
    } else {
        format!("{}/{}G", used_gib, total_gib)
    }
}

fn ratio_colour(ratio: f64) -> &'static str {
    if ratio >= 0.90 {
        "systemRedColor"
    } else if ratio >= 0.75 {
        "systemOrangeColor"
    } else if ratio >= 0.50 {
        "systemYellowColor"
    } else {
        "systemGreenColor"
    }
}

fn ratio_tint_bg(ratio: f64) -> &'static str {
    if ratio >= 0.90 {
        "#ef444424"
    } else if ratio >= 0.75 {
        "#f9731622"
    } else if ratio >= 0.50 {
        "#eab30820"
    } else {
        "#22c55e1c"
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", taken)
    } else {
        taken
    }
}

fn vram_colour(gpu: &GpuInfo) -> &'static str {
    if gpu.is_free() {
        return "systemGreenColor";
    }
    let ratio = gpu.vram_ratio();
    let util = gpu.utilization_gpu.unwrap_or(0);
    if ratio >= 0.80 || util >= 85 {
        "systemRedColor"
    } else if ratio >= 0.35 || util >= 30 {
        "systemOrangeColor"
    } else {
        "systemYellowColor"
    }
}

fn tile_tint_bg(gpu: &GpuInfo) -> &'static str {
    if gpu.is_free() {
        return "#22c55e1c";
    }
    let ratio = gpu.vram_ratio();
    let util = gpu.utilization_gpu.unwrap_or(0);
    if ratio >= 0.80 || util >= 85 {
        "#ef444424"
    } else if ratio >= 0.35 || util >= 30 {
        "#f9731622"
    } else {
        "#eab30820"
    }
}

fn card_bg(selected: bool) -> &'static str {
    if selected { "#80808024" } else { "#80808012" }
}

fn card_border(selected: bool) -> Value {
    if selected {
        json!({ "width": 2, "colour": "controlAccentColor" })
    } else {
        json!({ "width": 1, "colour": "#80808024" })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostSizeClass {
    Two,  // 1-2 GPUs -> 2 cols
    Four, // 3-4 GPUs or offline/status -> 4 cols
    Full, // 5-8+ GPUs -> 8 cols
}

fn host_size_class(host: &HostGpuSnapshot) -> HostSizeClass {
    if host.status != HostStatus::Ok {
        return HostSizeClass::Four;
    }
    if host.gpus.is_empty() {
        return if host.sys.is_some() {
            HostSizeClass::Two
        } else {
            HostSizeClass::Four
        };
    }
    match host.gpus.len() {
        1..=2 => HostSizeClass::Two,
        3..=4 => HostSizeClass::Four,
        _ => HostSizeClass::Full,
    }
}

fn host_match_tokens(host: &HostGpuSnapshot) -> String {
    let mut parts = vec![host.host.clone()];
    if host.status == HostStatus::Ok {
        if !host.gpus.is_empty() {
            let free = host.free_gpu_count();
            parts.push(server_model_summary(&host.gpus, false));
            parts.push(
                if free > 0 {
                    "gpu free idle available"
                } else {
                    "gpu busy full used"
                }
                .to_string(),
            );
            for g in &host.gpus {
                for p in &g.processes {
                    parts.push(format!("{} {} {}", p.user, p.short_cmd, p.process_name));
                }
            }
        } else {
            parts.push("cpu node nogpu".to_string());
        }
        if let Some(ref sys) = host.sys {
            parts.push(format!("cpu ram disk {}c", sys.cpu_cores));
            if sys.cpu_pct >= 75.0 || sys.mem_pct() >= 75 || sys.disk_pct >= 85 {
                parts.push("high warn alert hot".to_string());
            } else {
                parts.push("low healthy ok".to_string());
            }
        }
    } else {
        parts.push(format!(
            "{:?} {}",
            host.status,
            host.error.as_deref().unwrap_or("")
        ));
    }
    parts.join(" ").to_ascii_lowercase()
}

fn filter_hosts<'a>(hosts: &'a [HostGpuSnapshot], query: &str) -> Vec<&'a HostGpuSnapshot> {
    let words: Vec<String> = query
        .split_whitespace()
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return hosts.iter().collect();
    }
    hosts
        .iter()
        .filter(|h| {
            let hay = host_match_tokens(h);
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect()
}

fn pack_rows_for_view(
    hosts: &[&HostGpuSnapshot],
    mode: LayoutMode,
    view: MonitorView,
) -> Vec<PackedRow> {
    if hosts.is_empty() {
        return Vec::new();
    }
    if view == MonitorView::System {
        let mut rows = Vec::new();
        let mut i = 0;
        while i < hosts.len() {
            let left = HalfSlot::Four(i);
            let right = if i + 1 < hosts.len() {
                HalfSlot::Four(i + 1)
            } else {
                HalfSlot::Empty
            };
            rows.push(PackedRow::Split { left, right });
            i += 2;
        }
        return rows;
    }
    pack_rows(hosts, mode)
}

fn pack_rows(hosts: &[&HostGpuSnapshot], mode: LayoutMode) -> Vec<PackedRow> {
    if hosts.is_empty() {
        return Vec::new();
    }

    match mode {
        LayoutMode::Optimal => {
            let mut fulls = Vec::new();
            let mut fours = Vec::new();
            let mut twos = Vec::new();

            for (idx, h) in hosts.iter().enumerate() {
                match host_size_class(h) {
                    HostSizeClass::Full => fulls.push(idx),
                    HostSizeClass::Four => fours.push(idx),
                    HostSizeClass::Two => twos.push(idx),
                }
            }

            let mut rows: Vec<PackedRow> = fulls.into_iter().map(PackedRow::Full).collect();

            // Build 4-col half-slots: all Four cards first, then paired Two cards
            let mut halves: Vec<HalfSlot> = fours.into_iter().map(HalfSlot::Four).collect();
            let mut i = 0;
            while i < twos.len() {
                let second = if i + 1 < twos.len() {
                    Some(twos[i + 1])
                } else {
                    None
                };
                halves.push(HalfSlot::Two(twos[i], second));
                i += 2;
            }

            let mut j = 0;
            while j < halves.len() {
                let left = halves[j].clone();
                let right = if j + 1 < halves.len() {
                    halves[j + 1].clone()
                } else {
                    HalfSlot::Empty
                };
                rows.push(PackedRow::Split { left, right });
                j += 2;
            }

            rows
        }
        LayoutMode::Priority => {
            let mut rows: Vec<PackedRow> = Vec::new();
            let mut cur_left = HalfSlot::Empty;
            let mut cur_right = HalfSlot::Empty;

            let flush_split =
                |rows: &mut Vec<PackedRow>, left: &mut HalfSlot, right: &mut HalfSlot| {
                    if *left != HalfSlot::Empty || *right != HalfSlot::Empty {
                        rows.push(PackedRow::Split {
                            left: std::mem::replace(left, HalfSlot::Empty),
                            right: std::mem::replace(right, HalfSlot::Empty),
                        });
                    }
                };

            for (idx, h) in hosts.iter().enumerate() {
                match host_size_class(h) {
                    HostSizeClass::Full => {
                        flush_split(&mut rows, &mut cur_left, &mut cur_right);
                        rows.push(PackedRow::Full(idx));
                    }
                    HostSizeClass::Four => {
                        if cur_left == HalfSlot::Empty {
                            cur_left = HalfSlot::Four(idx);
                        } else if cur_right == HalfSlot::Empty {
                            cur_right = HalfSlot::Four(idx);
                            flush_split(&mut rows, &mut cur_left, &mut cur_right);
                        } else {
                            flush_split(&mut rows, &mut cur_left, &mut cur_right);
                            cur_left = HalfSlot::Four(idx);
                        }
                    }
                    HostSizeClass::Two => match (&mut cur_left, &mut cur_right) {
                        (HalfSlot::Empty, _) => {
                            cur_left = HalfSlot::Two(idx, None);
                        }
                        (HalfSlot::Two(_, second @ None), HalfSlot::Empty) => {
                            *second = Some(idx);
                        }
                        (_, HalfSlot::Empty) => {
                            cur_right = HalfSlot::Two(idx, None);
                        }
                        (_, HalfSlot::Two(_, second @ None)) => {
                            *second = Some(idx);
                            flush_split(&mut rows, &mut cur_left, &mut cur_right);
                        }
                        _ => {
                            flush_split(&mut rows, &mut cur_left, &mut cur_right);
                            cur_left = HalfSlot::Two(idx, None);
                        }
                    },
                }
            }

            flush_split(&mut rows, &mut cur_left, &mut cur_right);
            rows
        }
    }
}

fn row_uid(row: &PackedRow, hosts: &[&HostGpuSnapshot]) -> String {
    match row {
        PackedRow::Full(i) => hosts[*i].host.clone(),
        PackedRow::Split { left, right } => {
            let mut names = Vec::new();
            for half in [left, right] {
                match half {
                    HalfSlot::Empty => {}
                    HalfSlot::Four(i) => names.push(hosts[*i].host.as_str()),
                    HalfSlot::Two(a, b) => {
                        names.push(hosts[*a].host.as_str());
                        if let Some(bi) = b {
                            names.push(hosts[*bi].host.as_str());
                        }
                    }
                }
            }
            names.join("|")
        }
    }
}

fn collect_placed_cards(rows: &[PackedRow], hosts: &[&HostGpuSnapshot]) -> Vec<PlacedCard> {
    let mut out = Vec::new();
    for (r_idx, row) in rows.iter().enumerate() {
        let ruid = row_uid(row, hosts);
        match row {
            PackedRow::Full(i) => out.push(PlacedCard {
                host: hosts[*i].host.clone(),
                snap_idx: *i,
                row: r_idx,
                row_uid: ruid,
                col: 0,
                colspan: 8,
            }),
            PackedRow::Split { left, right } => {
                match left {
                    HalfSlot::Empty => {}
                    HalfSlot::Four(i) => out.push(PlacedCard {
                        host: hosts[*i].host.clone(),
                        snap_idx: *i,
                        row: r_idx,
                        row_uid: ruid.clone(),
                        col: 0,
                        colspan: 4,
                    }),
                    HalfSlot::Two(a, b) => {
                        out.push(PlacedCard {
                            host: hosts[*a].host.clone(),
                            snap_idx: *a,
                            row: r_idx,
                            row_uid: ruid.clone(),
                            col: 0,
                            colspan: 2,
                        });
                        if let Some(bi) = b {
                            out.push(PlacedCard {
                                host: hosts[*bi].host.clone(),
                                snap_idx: *bi,
                                row: r_idx,
                                row_uid: ruid.clone(),
                                col: 2,
                                colspan: 2,
                            });
                        }
                    }
                }
                match right {
                    HalfSlot::Empty => {}
                    HalfSlot::Four(i) => out.push(PlacedCard {
                        host: hosts[*i].host.clone(),
                        snap_idx: *i,
                        row: r_idx,
                        row_uid: ruid.clone(),
                        col: 4,
                        colspan: 4,
                    }),
                    HalfSlot::Two(a, b) => {
                        out.push(PlacedCard {
                            host: hosts[*a].host.clone(),
                            snap_idx: *a,
                            row: r_idx,
                            row_uid: ruid.clone(),
                            col: 4,
                            colspan: 2,
                        });
                        if let Some(bi) = b {
                            out.push(PlacedCard {
                                host: hosts[*bi].host.clone(),
                                snap_idx: *bi,
                                row: r_idx,
                                row_uid: ruid.clone(),
                                col: 6,
                                colspan: 2,
                            });
                        }
                    }
                }
            }
        }
    }
    out
}

fn navigate_2d(
    placed: &[PlacedCard],
    total_rows: usize,
    current_host: &str,
    focus_zone: FocusZone,
    dir: NavDir,
) -> NavOutcome {
    if placed.is_empty() || total_rows == 0 {
        return NavOutcome::Noop;
    }

    if focus_zone == FocusZone::Search {
        return match dir {
            NavDir::Down => NavOutcome::SelectHost(placed[0].host.clone()),
            _ => NavOutcome::Noop,
        };
    }

    let Some(cur) = placed.iter().find(|p| p.host == current_host) else {
        return match dir {
            NavDir::Up => NavOutcome::FocusSearch,
            _ => NavOutcome::SelectHost(placed[0].host.clone()),
        };
    };

    match dir {
        NavDir::Right => {
            if let Some(next_same) = placed
                .iter()
                .filter(|p| p.row == cur.row && p.col > cur.col)
                .min_by_key(|p| p.col)
            {
                return NavOutcome::SelectHost(next_same.host.clone());
            }
            if cur.row + 1 < total_rows
                && let Some(first_next) = placed
                    .iter()
                    .filter(|p| p.row == cur.row + 1)
                    .min_by_key(|p| p.col)
            {
                return NavOutcome::SelectHost(first_next.host.clone());
            }
            NavOutcome::Noop
        }
        NavDir::Left => {
            if let Some(prev_same) = placed
                .iter()
                .filter(|p| p.row == cur.row && p.col < cur.col)
                .max_by_key(|p| p.col)
            {
                return NavOutcome::SelectHost(prev_same.host.clone());
            }
            if cur.row > 0
                && let Some(last_prev) = placed
                    .iter()
                    .filter(|p| p.row == cur.row - 1)
                    .max_by_key(|p| p.col)
            {
                return NavOutcome::SelectHost(last_prev.host.clone());
            }
            NavOutcome::Noop
        }
        NavDir::Up => {
            if cur.row == 0 {
                return NavOutcome::FocusSearch;
            }
            let target_row = cur.row - 1;
            let cx = cur.center_x();
            let candidates: Vec<&PlacedCard> =
                placed.iter().filter(|p| p.row == target_row).collect();
            if let Some(covering) = candidates
                .iter()
                .find(|p| cx >= p.col as f64 && cx <= (p.col + p.colspan) as f64)
            {
                return NavOutcome::SelectHost(covering.host.clone());
            }
            candidates
                .into_iter()
                .min_by(|a, b| {
                    let da = (a.center_x() - cx).abs();
                    let db = (b.center_x() - cx).abs();
                    da.partial_cmp(&db)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| a.col.cmp(&b.col))
                })
                .map(|p| NavOutcome::SelectHost(p.host.clone()))
                .unwrap_or(NavOutcome::Noop)
        }
        NavDir::Down => {
            if cur.row + 1 >= total_rows {
                return NavOutcome::Noop;
            }
            let target_row = cur.row + 1;
            let cx = cur.center_x();
            let candidates: Vec<&PlacedCard> =
                placed.iter().filter(|p| p.row == target_row).collect();
            if let Some(covering) = candidates
                .iter()
                .find(|p| cx >= p.col as f64 && cx <= (p.col + p.colspan) as f64)
            {
                return NavOutcome::SelectHost(covering.host.clone());
            }
            candidates
                .into_iter()
                .min_by(|a, b| {
                    let da = (a.center_x() - cx).abs();
                    let db = (b.center_x() - cx).abs();
                    da.partial_cmp(&db)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| a.col.cmp(&b.col))
                })
                .map(|p| NavOutcome::SelectHost(p.host.clone()))
                .unwrap_or(NavOutcome::Noop)
        }
    }
}

fn server_model_summary(gpus: &[GpuInfo], compact: bool) -> String {
    if gpus.is_empty() {
        return String::new();
    }
    let clean = |name: &str| -> String {
        if compact {
            name.replace("RTX PRO 6000 Blackwell", "PRO 6000")
        } else {
            name.to_string()
        }
    };
    let first = &gpus[0].short_name;
    if gpus.iter().all(|g| &g.short_name == first) {
        format!("{} ×{}", clean(first), gpus.len())
    } else {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for g in gpus {
            *counts.entry(clean(&g.short_name)).or_insert(0) += 1;
        }
        counts
            .into_iter()
            .map(|(name, n)| format!("{} ×{}", name, n))
            .collect::<Vec<_>>()
            .join(" + ")
    }
}

fn format_index_list(indices: &[u32]) -> String {
    if indices.is_empty() {
        return String::new();
    }
    let mut ranges = Vec::new();
    let mut start = indices[0];
    let mut prev = indices[0];
    for &idx in &indices[1..] {
        if idx == prev + 1 {
            prev = idx;
        } else {
            if start == prev {
                ranges.push(format!("#{}", start));
            } else {
                ranges.push(format!("#{}-{}", start, prev));
            }
            start = idx;
            prev = idx;
        }
    }
    if start == prev {
        ranges.push(format!("#{}", start));
    } else {
        ranges.push(format!("#{}-{}", start, prev));
    }
    ranges.join(",")
}

fn server_occupiers_line(host: &HostGpuSnapshot, colspan: usize) -> (String, &'static str) {
    let total = host.gpus.len();
    let free_indices: Vec<u32> = host
        .gpus
        .iter()
        .filter(|g| g.is_free())
        .map(|g| g.index)
        .collect();

    if free_indices.len() == total && total > 0 {
        let per_gpu = fmt_gib_compact(host.gpus[0].memory_total_mib);
        let text = match colspan {
            2 => {
                let model = server_model_summary(&host.gpus, true);
                format!("{} · free", model.split(" ×").next().unwrap_or(&model))
            }
            4 => format!("All {} free ({} ea)", total, per_gpu),
            _ => format!(
                "All {} GPUs free — {} GiB VRAM each ready",
                total,
                fmt_gib(host.gpus[0].memory_total_mib)
            ),
        };
        return (text, "systemGreenColor");
    }

    let mut user_order: Vec<String> = Vec::new();
    let mut user_gpus: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    let mut user_cmds: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut user_mem_mib: BTreeMap<String, u64> = BTreeMap::new();
    let mut unattributed_busy: Vec<u32> = Vec::new();

    for gpu in &host.gpus {
        if gpu.is_free() {
            continue;
        }
        if gpu.processes.is_empty() {
            unattributed_busy.push(gpu.index);
            continue;
        }
        let mut gpu_users_seen = Vec::new();
        for p in &gpu.processes {
            if !user_order.contains(&p.user) {
                user_order.push(p.user.clone());
            }
            if !gpu_users_seen.contains(&p.user) {
                gpu_users_seen.push(p.user.clone());
                user_gpus.entry(p.user.clone()).or_default().push(gpu.index);
            }
            if !p.short_cmd.is_empty() && p.short_cmd != "python" && p.short_cmd != "python3" {
                let cmds = user_cmds.entry(p.user.clone()).or_default();
                if !cmds.contains(&p.short_cmd) {
                    cmds.push(p.short_cmd.clone());
                }
            }
            *user_mem_mib.entry(p.user.clone()).or_insert(0) += p.used_memory_mib.unwrap_or(0);
        }
    }

    if colspan <= 2 {
        let model = server_model_summary(&host.gpus, true);
        let short_m = model.split(" ×").next().unwrap_or(&model);
        let user_part = if let Some(u) = user_order.first() {
            if user_order.len() > 1 {
                format!("{}+{}", u, user_order.len() - 1)
            } else {
                u.clone()
            }
        } else {
            "active".to_string()
        };
        return (format!("{} · {}", short_m, user_part), "labelColor");
    }

    let compact = colspan <= 4;
    let mut segments = Vec::new();
    for u in user_order {
        let idxs = user_gpus.get(&u).cloned().unwrap_or_default();
        let mem = *user_mem_mib.get(&u).unwrap_or(&0);
        let cmds = user_cmds.get(&u).cloned().unwrap_or_default();
        if compact {
            if let Some(first_cmd) = cmds.first() {
                segments.push(format!(
                    "{} ×{} ({})",
                    u,
                    idxs.len(),
                    truncate_chars(first_cmd, 14)
                ));
            } else {
                segments.push(format!("{} ×{}", u, idxs.len()));
            }
        } else {
            let mut details = vec![format!("×{} {}", idxs.len(), format_index_list(&idxs))];
            if let Some(first_cmd) = cmds.first() {
                details.push(first_cmd.clone());
            }
            if mem > 0 {
                details.push(fmt_gib_compact(mem));
            }
            segments.push(format!("{} ({})", u, details.join(" · ")));
        }
    }
    if !unattributed_busy.is_empty() {
        segments.push(format!(
            "active ({})",
            format_index_list(&unattributed_busy)
        ));
    }

    let mut line = if segments.is_empty() {
        String::new()
    } else if compact {
        segments.join(", ")
    } else {
        format!("Busy: {}", segments.join("  |  "))
    };

    if !free_indices.is_empty() {
        if !line.is_empty() {
            line.push_str(if compact { " · " } else { "   ·   " });
        }
        line.push_str(&format!("Free {}", format_index_list(&free_indices)));
    } else if !line.is_empty() && !compact {
        line.push_str("   ·   Full");
    }

    (line, "labelColor")
}

/// Single-line bottom caption for a GPU tile (never overlaps horizontally).
fn gpu_tile_caption(gpu: &GpuInfo) -> (String, &'static str) {
    if gpu.is_free() {
        let txt = match gpu.temperature_c {
            Some(t) => format!("FREE · {}°", t),
            None => "FREE".to_string(),
        };
        return (txt, "systemGreenColor");
    }
    let mut distinct_users = Vec::new();
    for p in &gpu.processes {
        if !distinct_users.contains(&p.user) {
            distinct_users.push(p.user.clone());
        }
    }
    let user = match distinct_users.len() {
        0 => "active".to_string(),
        1 => distinct_users[0].clone(),
        n => format!("{}+{}", distinct_users[0], n - 1),
    };
    let txt = match gpu.utilization_gpu {
        Some(u) => format!("{} · {}%", user, u),
        None => user,
    };
    (txt, "secondaryLabelColor")
}

fn compact_process_cmd(p: &GpuProcess) -> String {
    let raw = if !p.full_args.is_empty() {
        p.full_args.trim()
    } else {
        p.process_name.trim()
    };
    let mut parts = raw.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    let rest = parts.next().map(str::trim).unwrap_or("");

    let base = first.rsplit('/').next().unwrap_or(first);
    let is_python = base == "python" || base.starts_with("python3");

    let cleaned = if is_python && !rest.is_empty() {
        if !p.short_cmd.is_empty() && p.short_cmd != "python" && p.short_cmd != "python3" {
            if !rest.contains(&p.short_cmd) {
                format!("[{}] {}", p.short_cmd, rest)
            } else {
                rest.to_string()
            }
        } else {
            rest.to_string()
        }
    } else if !p.short_cmd.is_empty() && raw.starts_with('/') {
        if rest.is_empty() {
            p.short_cmd.clone()
        } else {
            format!("{} {}", p.short_cmd, rest)
        }
    } else {
        raw.to_string()
    };

    truncate_chars(&cleaned, 110)
}

fn host_system_detail_text(host: &HostGpuSnapshot) -> String {
    if host.status != HostStatus::Ok {
        let sub_msg = host.error.as_deref().unwrap_or("Unavailable");
        return format!("{} — {:?} · {}", host.host, host.status, sub_msg);
    }
    let Some(ref sys) = host.sys else {
        return format!("{} — No Linux system metrics available", host.host);
    };

    let mut lines = vec![format!(
        "{} · {} cores · up {} · {}ms · ↩ SSH",
        host.host,
        sys.cpu_cores,
        sys.uptime_compact(),
        host.latency_ms
    )];
    lines.push(format!(
        "• CPU   {:.0}%  ·  Load {:.2} / {:.2} / {:.2} (1m / 5m / 15m)",
        sys.cpu_pct, sys.load_1m, sys.load_5m, sys.load_15m
    ));
    let mem_free_mib = sys.mem_total_mib.saturating_sub(sys.mem_used_mib);
    let swap_part = if sys.swap_total_mib > 0 {
        format!(
            "  ·  Swap {}",
            fmt_vram_pair(sys.swap_used_mib, sys.swap_total_mib)
        )
    } else {
        String::new()
    };
    lines.push(format!(
        "• RAM   {} ({}%, {} free){}",
        fmt_vram_pair(sys.mem_used_mib, sys.mem_total_mib),
        sys.mem_pct(),
        fmt_gib_compact(mem_free_mib),
        swap_part
    ));
    if sys.disk_total_gib > 0 {
        let disk_free_gib = sys.disk_total_gib.saturating_sub(sys.disk_used_gib);
        lines.push(format!(
            "• Disk  /  {} ({}% used, {} free)",
            fmt_disk_pair(sys.disk_used_gib, sys.disk_total_gib),
            sys.disk_pct,
            fmt_gib_or_tib(disk_free_gib)
        ));
    }
    if !host.gpus.is_empty() {
        let free = host.free_gpu_count();
        let total = host.gpus.len();
        let used_mib: u64 = host.gpus.iter().map(|g| g.memory_used_mib).sum();
        let cap_mib: u64 = host.gpus.iter().map(|g| g.memory_total_mib).sum();
        lines.push(format!(
            "• GPUs  {}  ·  {}/{} FREE ({} VRAM)",
            server_model_summary(&host.gpus, false),
            free,
            total,
            fmt_vram_pair(used_mib, cap_mib)
        ));
    }
    lines.join("\n")
}

fn host_detail_text(host: &HostGpuSnapshot, view: MonitorView) -> String {
    if view == MonitorView::System {
        return host_system_detail_text(host);
    }
    if host.status == HostStatus::Ok && host.gpus.is_empty() && host.sys.is_some() {
        return host_system_detail_text(host);
    }
    if host.status != HostStatus::Ok || host.gpus.is_empty() {
        let sub_msg = host.error.as_deref().unwrap_or("Unavailable");
        return format!("{} — {:?} · {}", host.host, host.status, sub_msg);
    }

    let sys_suffix = host
        .sys
        .as_ref()
        .map(|s| {
            format!(
                " · CPU {:.0}% · RAM {}",
                s.cpu_pct,
                fmt_vram_pair(s.mem_used_mib, s.mem_total_mib)
            )
        })
        .unwrap_or_default();

    let total = host.gpus.len();
    let free_indices: Vec<u32> = host
        .gpus
        .iter()
        .filter(|g| g.is_free())
        .map(|g| g.index)
        .collect();
    let full_model = host.gpus.first().map(|g| g.name.as_str()).unwrap_or("GPU");

    if free_indices.len() == total {
        let per_gpu = fmt_gib_compact(host.gpus[0].memory_total_mib);
        let min_t = host.gpus.iter().filter_map(|g| g.temperature_c).min();
        let max_t = host.gpus.iter().filter_map(|g| g.temperature_c).max();
        let temp_range = match (min_t, max_t) {
            (Some(a), Some(b)) if a == b => format!(" · {}°C", a),
            (Some(a), Some(b)) => format!(" · {}-{}°C", a, b),
            _ => String::new(),
        };
        return format!(
            "{} · {} ×{} — All idle ({} ea{}){} · ↩ SSH",
            host.host, full_model, total, per_gpu, temp_range, sys_suffix
        );
    }

    let free_tag = if free_indices.is_empty() {
        "Full".to_string()
    } else {
        format!("Free {}", format_index_list(&free_indices))
    };

    let mut lines = vec![format!(
        "{} · {} · {}{}",
        host.host, full_model, free_tag, sys_suffix
    )];

    struct JobGroup {
        user: String,
        cmd: String,
        gpus: Vec<u32>,
        pids: Vec<u32>,
        mems: Vec<u64>,
    }

    let mut groups: Vec<JobGroup> = Vec::new();
    let mut unattributed: Vec<u32> = Vec::new();

    for gpu in &host.gpus {
        if gpu.is_free() {
            continue;
        }
        if gpu.processes.is_empty() {
            unattributed.push(gpu.index);
            continue;
        }
        for p in &gpu.processes {
            let cmd = compact_process_cmd(p);
            if let Some(g) = groups.iter_mut().find(|g| g.user == p.user && g.cmd == cmd) {
                if !g.gpus.contains(&gpu.index) {
                    g.gpus.push(gpu.index);
                }
                g.pids.push(p.pid);
                if let Some(m) = p.used_memory_mib {
                    g.mems.push(m);
                }
            } else {
                groups.push(JobGroup {
                    user: p.user.clone(),
                    cmd,
                    gpus: vec![gpu.index],
                    pids: vec![p.pid],
                    mems: p.used_memory_mib.into_iter().collect(),
                });
            }
        }
    }

    const MAX_JOB_LINES: usize = 8;
    for g in groups.iter().take(MAX_JOB_LINES) {
        let gpu_range = format_index_list(&g.gpus);
        let mem_str = if g.mems.is_empty() {
            String::new()
        } else if g.mems.len() == 1 {
            fmt_gib_compact(g.mems[0])
        } else {
            let min_m = *g.mems.iter().min().unwrap();
            let max_m = *g.mems.iter().max().unwrap();
            if max_m.saturating_sub(min_m) <= 512 {
                format!("{}×{}", fmt_gib_compact(max_m), g.mems.len())
            } else {
                format!(
                    "{}-{}×{}",
                    fmt_gib_compact(min_m),
                    fmt_gib_compact(max_m),
                    g.mems.len()
                )
            }
        };

        let pid_str = if g.pids.len() == 1 {
            format!("PID {}", g.pids[0])
        } else {
            format!("{} PIDs", g.pids.len())
        };

        let meta = if mem_str.is_empty() {
            pid_str
        } else {
            format!("{} · {}", mem_str, pid_str)
        };

        lines.push(format!(
            "• {}  {} ({}) — {}",
            gpu_range, g.user, meta, g.cmd
        ));
    }

    if groups.len() > MAX_JOB_LINES {
        lines.push(format!(
            "• +{} more active job(s)…",
            groups.len() - MAX_JOB_LINES
        ));
    }

    if !unattributed.is_empty() {
        lines.push(format!(
            "• {}  active (no compute PID reported)",
            format_index_list(&unattributed)
        ));
    }

    lines.join("\n")
}

#[allow(clippy::too_many_arguments)]
fn set_tile(
    row: &mut Map<String, Value>,
    slot: &str,
    idx: usize,
    top_txt: String,
    ratio: f64,
    bar_col: &str,
    bg_tint: &str,
    sub_txt: String,
    sub_col: &str,
) {
    let tp = format!("{}_g{}", slot, idx);
    row.insert(format!("{}.hidden", tp), json!(false));
    row.insert(format!("{}.background", tp), json!(bg_tint));
    row.insert(format!("{}_t.text", tp), json!(top_txt));
    row.insert(format!("{}_t.colour", tp), json!(bar_col));
    row.insert(format!("{}_b.progress", tp), json!(ratio.clamp(0.0, 1.0)));
    row.insert(format!("{}_b.colour", tp), json!(bar_col));
    row.insert(format!("{}_s.text", tp), json!(sub_txt));
    row.insert(format!("{}_s.colour", tp), json!(sub_col));
}

fn populate_system_tiles(
    row: &mut Map<String, Value>,
    slot: &str,
    colspan: usize,
    host: &HostGpuSnapshot,
    sys: &SystemMetrics,
) {
    let cpu_r = (sys.cpu_pct as f64 / 100.0).clamp(0.0, 1.0);
    let mem_r = sys.mem_ratio();
    let disk_r = sys.disk_ratio();
    let worst = cpu_r.max(mem_r).max(disk_r);
    let dot_col = ratio_colour(worst);
    let cpu_badge_col = ratio_colour(cpu_r);

    row.insert(format!("{}_dot.contenttintcolour", slot), json!(dot_col));
    let hdr_text = if colspan <= 2 {
        host.host.clone()
    } else {
        format!(
            "{} · {}c · {}",
            host.host,
            sys.cpu_cores,
            fmt_gib_compact(sys.mem_total_mib)
        )
    };
    row.insert(format!("{}_hdr.text", slot), json!(hdr_text));
    row.insert(
        format!("{}_fre.text", slot),
        json!(format!("CPU {:.0}%", sys.cpu_pct)),
    );
    row.insert(format!("{}_fre.colour", slot), json!(cpu_badge_col));
    if colspan > 2 {
        row.insert(
            format!("{}_sta.text", slot),
            json!(format!(
                "up {} · {}ms",
                sys.uptime_compact(),
                host.latency_ms
            )),
        );
        row.insert(format!("{}_sta.colour", slot), json!("secondaryLabelColor"));
    }

    let occ_text = if colspan <= 2 {
        format!("Disk {}% · up {}", sys.disk_pct, sys.uptime_compact())
    } else {
        format!(
            "Load {:.2} / {:.2} / {:.2}",
            sys.load_1m, sys.load_5m, sys.load_15m
        )
    };
    let pwr_text = if !host.gpus.is_empty() {
        format!("{}/{} GPU", host.free_gpu_count(), host.gpus.len())
    } else {
        "CPU node".to_string()
    };
    row.insert(format!("{}_occ.text", slot), json!(occ_text));
    row.insert(format!("{}_occ.colour", slot), json!("secondaryLabelColor"));
    row.insert(format!("{}_pwr.text", slot), json!(pwr_text));

    // Tile 0: CPU
    set_tile(
        row,
        slot,
        0,
        format!("CPU {:.0}%", sys.cpu_pct),
        cpu_r,
        ratio_colour(cpu_r),
        ratio_tint_bg(cpu_r),
        format!("{}c · L {:.1}", sys.cpu_cores, sys.load_1m),
        "secondaryLabelColor",
    );

    // Tile 1: RAM
    let mem_free = sys.mem_total_mib.saturating_sub(sys.mem_used_mib);
    set_tile(
        row,
        slot,
        1,
        format!("RAM {}", fmt_vram_pair(sys.mem_used_mib, sys.mem_total_mib)),
        mem_r,
        ratio_colour(mem_r),
        ratio_tint_bg(mem_r),
        format!("{}% · {} free", sys.mem_pct(), fmt_gib_compact(mem_free)),
        "secondaryLabelColor",
    );

    if colspan >= 4 {
        // Tile 2: Disk /
        let disk_free = sys.disk_total_gib.saturating_sub(sys.disk_used_gib);
        set_tile(
            row,
            slot,
            2,
            format!(
                "DSK {}",
                fmt_disk_pair(sys.disk_used_gib, sys.disk_total_gib)
            ),
            disk_r,
            ratio_colour(disk_r),
            ratio_tint_bg(disk_r),
            format!("{}% · {} free", sys.disk_pct, fmt_gib_or_tib(disk_free)),
            "secondaryLabelColor",
        );

        // Tile 3: GPU summary (if GPU server) or Swap / Uptime (if CPU-only server)
        if !host.gpus.is_empty() {
            let free = host.free_gpu_count();
            let total = host.gpus.len();
            let used_mib: u64 = host.gpus.iter().map(|g| g.memory_used_mib).sum();
            let cap_mib: u64 = host.gpus.iter().map(|g| g.memory_total_mib).sum();
            let gpu_r = if cap_mib > 0 {
                (used_mib as f64 / cap_mib as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let gcol = if free > 0 {
                "systemGreenColor"
            } else {
                "systemRedColor"
            };
            let gbg = if free > 0 { "#22c55e1c" } else { "#ef444424" };
            set_tile(
                row,
                slot,
                3,
                format!("GPU {}/{} FREE", free, total),
                gpu_r,
                gcol,
                gbg,
                format!("{} VRAM", fmt_vram_pair(used_mib, cap_mib)),
                "secondaryLabelColor",
            );
        } else if sys.swap_total_mib > 0 {
            let sr = sys.swap_ratio();
            set_tile(
                row,
                slot,
                3,
                format!(
                    "SWP {}",
                    fmt_vram_pair(sys.swap_used_mib, sys.swap_total_mib)
                ),
                sr,
                ratio_colour(sr),
                ratio_tint_bg(sr),
                format!("up {}", sys.uptime_compact()),
                "secondaryLabelColor",
            );
        } else {
            set_tile(
                row,
                slot,
                3,
                format!("UP {}", sys.uptime_compact()),
                0.0,
                "systemTealColor",
                "#14b8a61c",
                format!("{} cores", sys.cpu_cores),
                "secondaryLabelColor",
            );
        }
    }

    for i in (if colspan >= 4 { 4 } else { 2 })..colspan {
        let tp = format!("{}_g{}", slot, i);
        row.insert(format!("{}.hidden", tp), json!(true));
        row.insert(format!("{}.background", tp), Value::Null);
    }
}

/// Populate a single card slot (`f`, `l4`, `l2a`, `l2b`, `r4`, `r2a`, `r2b`) inside a dataview row.
fn populate_slot(
    row: &mut Map<String, Value>,
    slot: &str,
    colspan: usize,
    host: &HostGpuSnapshot,
    selected: bool,
    view: MonitorView,
) {
    row.insert(format!("{}_host", slot), json!(host.host));
    row.insert(format!("{}.hidden", slot), json!(false));
    row.insert(format!("{}.background", slot), json!(card_bg(selected)));
    row.insert(format!("{}.border", slot), card_border(selected));

    if host.status == HostStatus::Ok
        && (view == MonitorView::System || host.gpus.is_empty())
        && let Some(ref sys) = host.sys
    {
        populate_system_tiles(row, slot, colspan, host, sys);
        return;
    }

    if host.status == HostStatus::Ok && !host.gpus.is_empty() {
        let free = host.free_gpu_count();
        let total = host.gpus.len();
        let total_used_mib: u64 = host.gpus.iter().map(|g| g.memory_used_mib).sum();
        let total_vram_mib: u64 = host.gpus.iter().map(|g| g.memory_total_mib).sum();
        let max_temp = host.gpus.iter().filter_map(|g| g.temperature_c).max();
        let total_draw_w: f32 = host.gpus.iter().filter_map(|g| g.power_draw_w).sum();
        let total_limit_w: f32 = host.gpus.iter().filter_map(|g| g.power_limit_w).sum();

        let (dot_col, free_col) = if free > 0 {
            ("systemGreenColor", "systemGreenColor")
        } else {
            ("systemRedColor", "systemRedColor")
        };

        let free_text = format!("{}/{} FREE", free, total);
        let model_text = if colspan <= 2 {
            String::new()
        } else {
            server_model_summary(&host.gpus, colspan <= 4)
        };
        let stats_text = match colspan {
            2 => String::new(),
            4 => format!(
                "{}/{}",
                fmt_gib_compact(total_used_mib),
                fmt_gib_compact(total_vram_mib)
            ),
            _ => {
                let sys_part = host
                    .sys
                    .as_ref()
                    .map(|s| {
                        format!(
                            " · CPU {:.0}% · RAM {}",
                            s.cpu_pct,
                            fmt_vram_pair(s.mem_used_mib, s.mem_total_mib)
                        )
                    })
                    .unwrap_or_default();
                let temp_part = max_temp.map(|t| format!(" · {}°C", t)).unwrap_or_default();
                format!(
                    "{}/{}G{}{} · {}ms",
                    fmt_gib_compact(total_used_mib).trim_end_matches('G'),
                    fmt_gib_compact(total_vram_mib).trim_end_matches('G'),
                    temp_part,
                    sys_part,
                    host.latency_ms
                )
            }
        };

        let (occ_text, occ_col) = server_occupiers_line(host, colspan);
        let pwr_text = match colspan {
            2 => format!(
                "{}/{}",
                fmt_gib_compact(total_used_mib),
                fmt_gib_compact(total_vram_mib)
            ),
            4 => match (max_temp, total_draw_w > 0.0) {
                (Some(t), true) => format!("{}° · {:.0}W", t, total_draw_w),
                (Some(t), false) => format!("{}°C", t),
                (None, true) => format!("{:.0}W", total_draw_w),
                (None, false) => String::new(),
            },
            _ => {
                if total_limit_w > 0.0 {
                    format!("{:.0}W / {:.0}W", total_draw_w, total_limit_w)
                } else if total_draw_w > 0.0 {
                    format!("{:.0}W", total_draw_w)
                } else {
                    String::new()
                }
            }
        };

        let hdr_text = if colspan <= 2 || model_text.is_empty() {
            host.host.clone()
        } else if colspan == 8 {
            format!("{}  ·  {}", host.host, model_text)
        } else {
            format!("{} · {}", host.host, model_text)
        };

        row.insert(format!("{}_dot.contenttintcolour", slot), json!(dot_col));
        row.insert(format!("{}_hdr.text", slot), json!(hdr_text));
        if colspan > 2 {
            row.insert(format!("{}_sta.text", slot), json!(stats_text));
        }
        row.insert(format!("{}_fre.text", slot), json!(free_text));
        row.insert(format!("{}_fre.colour", slot), json!(free_col));
        row.insert(format!("{}_occ.text", slot), json!(occ_text));
        row.insert(format!("{}_occ.colour", slot), json!(occ_col));
        row.insert(format!("{}_pwr.text", slot), json!(pwr_text));

        for i in 0..colspan {
            let tp = format!("{}_g{}", slot, i);
            if i < host.gpus.len() {
                if i == colspan - 1 && host.gpus.len() > colspan {
                    let extra = host.gpus.len() - (colspan - 1);
                    row.insert(format!("{}.hidden", tp), json!(false));
                    row.insert(format!("{}.background", tp), json!("#80808020"));
                    row.insert(format!("{}_t.text", tp), json!(format!("+{} GPUs", extra)));
                    row.insert(format!("{}_t.colour", tp), json!("secondaryLabelColor"));
                    row.insert(format!("{}_b.progress", tp), json!(0.0));
                    row.insert(format!("{}_b.colour", tp), json!("systemGrayColor"));
                    row.insert(format!("{}_s.text", tp), json!("see detail"));
                    row.insert(format!("{}_s.colour", tp), json!("secondaryLabelColor"));
                } else {
                    let gpu = &host.gpus[i];
                    let col = vram_colour(gpu);
                    let top_txt = format!(
                        "#{} {}",
                        gpu.index,
                        fmt_vram_pair(gpu.memory_used_mib, gpu.memory_total_mib)
                    );
                    let (sub_txt, sub_col) = gpu_tile_caption(gpu);

                    row.insert(format!("{}.hidden", tp), json!(false));
                    row.insert(format!("{}.background", tp), json!(tile_tint_bg(gpu)));
                    row.insert(format!("{}_t.text", tp), json!(top_txt));
                    row.insert(format!("{}_t.colour", tp), json!(col));
                    row.insert(format!("{}_b.progress", tp), json!(gpu.vram_ratio()));
                    row.insert(format!("{}_b.colour", tp), json!(col));
                    row.insert(format!("{}_s.text", tp), json!(sub_txt));
                    row.insert(format!("{}_s.colour", tp), json!(sub_col));
                }
            } else {
                row.insert(format!("{}.hidden", tp), json!(true));
                row.insert(format!("{}.background", tp), Value::Null);
            }
        }
    } else {
        let (dot_col, badge, badge_col, sub_msg) = match host.status {
            HostStatus::Connecting => (
                "systemBlueColor",
                "CONNECTING…",
                "systemBlueColor",
                "Opening warm SSH connection…".to_string(),
            ),
            HostStatus::HostKeyError => (
                "systemRedColor",
                "HOST KEY ERR",
                "systemRedColor",
                host.error
                    .clone()
                    .unwrap_or_else(|| "Host key verification failed".to_string()),
            ),
            HostStatus::AuthError => (
                "systemOrangeColor",
                "AUTH ERR",
                "systemOrangeColor",
                host.error
                    .clone()
                    .unwrap_or_else(|| "SSH authentication failed".to_string()),
            ),
            HostStatus::NoGpu => (
                "systemGrayColor",
                "NO GPU",
                "secondaryLabelColor",
                host.error
                    .clone()
                    .unwrap_or_else(|| "No NVIDIA GPU detected".to_string()),
            ),
            HostStatus::Offline => (
                "systemGrayColor",
                "OFFLINE",
                "secondaryLabelColor",
                host.error
                    .clone()
                    .unwrap_or_else(|| "Server unreachable".to_string()),
            ),
            _ => (
                "systemRedColor",
                "ERROR",
                "systemRedColor",
                host.error
                    .clone()
                    .unwrap_or_else(|| "Failed to query host".to_string()),
            ),
        };

        row.insert(format!("{}_dot.contenttintcolour", slot), json!(dot_col));
        row.insert(format!("{}_hdr.text", slot), json!(host.host));
        if view == MonitorView::System {
            row.insert(format!("{}_fre.text", slot), json!(badge));
            row.insert(format!("{}_fre.colour", slot), json!(badge_col));
            row.insert(
                format!("{}_sta.text", slot),
                json!(format!("{}ms", host.latency_ms)),
            );
            row.insert(format!("{}_sta.colour", slot), json!("secondaryLabelColor"));
            row.insert(format!("{}_occ.text", slot), json!(sub_msg));
            row.insert(format!("{}_occ.colour", slot), json!(badge_col));
            row.insert(format!("{}_pwr.text", slot), json!(""));
        } else {
            if colspan > 2 {
                row.insert(
                    format!("{}_sta.text", slot),
                    json!(format!("{}ms", host.latency_ms)),
                );
            }
            row.insert(format!("{}_fre.text", slot), json!(badge));
            row.insert(format!("{}_fre.colour", slot), json!(badge_col));
            row.insert(format!("{}_occ.text", slot), json!(sub_msg));
            row.insert(format!("{}_occ.colour", slot), json!(badge_col));
            row.insert(format!("{}_pwr.text", slot), json!(""));
        }

        for i in 0..colspan {
            let tp = format!("{}_g{}", slot, i);
            row.insert(format!("{}.hidden", tp), json!(true));
            row.insert(format!("{}.background", tp), Value::Null);
        }
    }
}

fn build_dataview_rows(
    packed: &[PackedRow],
    hosts: &[&HostGpuSnapshot],
    selected_host: &str,
    view: MonitorView,
) -> Vec<Value> {
    let mut rows = Vec::with_capacity(packed.len());
    for prow in packed {
        let mut row = Map::new();
        let uid = row_uid(prow, hosts);
        row.insert("uid".into(), json!(uid));

        // Hide all top-level modes by default (cell.init also resets these on reuse)
        row.insert("f.hidden".into(), json!(true));
        row.insert("splitRow.hidden".into(), json!(true));
        row.insert("l4.hidden".into(), json!(true));
        row.insert("l22.hidden".into(), json!(true));
        row.insert("l2a.hidden".into(), json!(true));
        row.insert("l2b.hidden".into(), json!(true));
        row.insert("r4.hidden".into(), json!(true));
        row.insert("r22.hidden".into(), json!(true));
        row.insert("r2a.hidden".into(), json!(true));
        row.insert("r2b.hidden".into(), json!(true));

        match prow {
            PackedRow::Full(idx) => {
                let h = hosts[*idx];
                populate_slot(&mut row, "f", 8, h, h.host == selected_host, view);
            }
            PackedRow::Split { left, right } => {
                row.insert("splitRow.hidden".into(), json!(false));
                match left {
                    HalfSlot::Empty => {}
                    HalfSlot::Four(idx) => {
                        let h = hosts[*idx];
                        populate_slot(&mut row, "l4", 4, h, h.host == selected_host, view);
                    }
                    HalfSlot::Two(a, b) => {
                        row.insert("l22.hidden".into(), json!(false));
                        let ha = hosts[*a];
                        populate_slot(&mut row, "l2a", 2, ha, ha.host == selected_host, view);
                        if let Some(bi) = b {
                            let hb = hosts[*bi];
                            populate_slot(&mut row, "l2b", 2, hb, hb.host == selected_host, view);
                        }
                    }
                }
                match right {
                    HalfSlot::Empty => {}
                    HalfSlot::Four(idx) => {
                        let h = hosts[*idx];
                        populate_slot(&mut row, "r4", 4, h, h.host == selected_host, view);
                    }
                    HalfSlot::Two(a, b) => {
                        row.insert("r22.hidden".into(), json!(false));
                        let ha = hosts[*a];
                        populate_slot(&mut row, "r2a", 2, ha, ha.host == selected_host, view);
                        if let Some(bi) = b {
                            let hb = hosts[*bi];
                            populate_slot(&mut row, "r2b", 2, hb, hb.host == selected_host, view);
                        }
                    }
                }
            }
        }

        rows.push(Value::Object(row));
    }
    rows
}

fn build_sys_dataview_rows(
    packed: &[PackedRow],
    hosts: &[&HostGpuSnapshot],
    selected_host: &str,
) -> Vec<Value> {
    let mut rows = Vec::with_capacity(packed.len());
    for prow in packed {
        let mut row = Map::new();
        let uid = row_uid(prow, hosts);
        row.insert("uid".into(), json!(uid));
        row.insert("s0.hidden".into(), json!(true));
        row.insert("s1.hidden".into(), json!(true));

        if let PackedRow::Split { left, right } = prow {
            if let HalfSlot::Four(idx) = left {
                let h = hosts[*idx];
                populate_slot(
                    &mut row,
                    "s0",
                    4,
                    h,
                    h.host == selected_host,
                    MonitorView::System,
                );
            }
            if let HalfSlot::Four(idx) = right {
                let h = hosts[*idx];
                populate_slot(
                    &mut row,
                    "s1",
                    4,
                    h,
                    h.host == selected_host,
                    MonitorView::System,
                );
            }
        }
        rows.push(Value::Object(row));
    }
    rows
}

const WINDOW_WIDTH: u32 = 840;
const GPU_CHROME_HEIGHT: u32 = 140;
const GPU_ROW_HEIGHT: u32 = 104;
const GPU_ROW_SPACING: u32 = 6;
const GPU_RACK_MAX_HEIGHT: u32 = 660;
const DETAIL_LINE_HEIGHT: u32 = 14;
const DETAIL_LINE_SPACING: u32 = 2;

fn detail_signature(lines: &[String], active: bool) -> u32 {
    let mut h: u32 = 2166136261;
    h = (h ^ u32::from(active)).wrapping_mul(16777619);
    for line in lines {
        for b in line.as_bytes() {
            h = (h ^ u32::from(*b)).wrapping_mul(16777619);
        }
        h = (h ^ 0xff).wrapping_mul(16777619);
    }
    h
}

fn compute_detail_card_height(line_count: usize, active: bool) -> u32 {
    let n = line_count.max(1) as u32;
    let pad = if active { 10 } else { 4 };
    pad + n * DETAIL_LINE_HEIGHT + n.saturating_sub(1) * DETAIL_LINE_SPACING
}

fn compute_gpu_window_height(num_rows: usize, line_count: usize, active: bool) -> u32 {
    let rack_h = if num_rows == 0 {
        72
    } else {
        ((num_rows as u32) * GPU_ROW_HEIGHT
            + (num_rows.saturating_sub(1) as u32) * GPU_ROW_SPACING
            + 2)
        .min(GPU_RACK_MAX_HEIGHT)
    };
    let detail_card_h = compute_detail_card_height(line_count, active);
    (GPU_CHROME_HEIGHT + rack_h + detail_card_h).clamp(240, 880)
}

fn build_detail_card_component(lines: &[String], active: bool) -> Value {
    let components: Vec<Value> = lines
        .iter()
        .enumerate()
        .map(|(idx, line)| {
            if active && idx == 0 {
                json!({
                    "type": "label",
                    "text": line,
                    "font": {
                        "size": 11,
                        "weight": "semibold",
                        "monospaced": "digits"
                    },
                    "colour": "labelColor",
                    "linebreak": "truncatetail"
                })
            } else {
                json!({
                    "type": "label",
                    "text": line,
                    "font": {
                        "size": 11,
                        "monospaced": "digits"
                    },
                    "colour": "secondaryLabelColor",
                    "linebreak": "truncatetail"
                })
            }
        })
        .collect();

    if active {
        json!({
            "id": "detailCard",
            "type": "view",
            "layout": "inline",
            "direction": "vertical",
            "padding": 5,
            "spacing": DETAIL_LINE_SPACING,
            "cornerradius": 8,
            "cliptobounds": true,
            "background": "#80808014",
            "border": {
                "width": 1,
                "colour": "#80808028"
            },
            "components": components
        })
    } else {
        json!({
            "id": "detailCard",
            "type": "view",
            "layout": "inline",
            "direction": "vertical",
            "padding": 2,
            "spacing": 0,
            "components": components
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusTarget {
    Keep,
    Search,
    Grid,
}

#[allow(clippy::too_many_arguments)]
fn build_dashboard_action(
    all_hosts: &[HostGpuSnapshot],
    daemon: Option<&DaemonMeta>,
    cfg: &AppConfig,
    view: MonitorView,
    requested_host: &str,
    query: &str,
    focus_zone: FocusZone,
    focus_target: FocusTarget,
    prev_detail_sig: u32,
    prev_win_h: u32,
    pulse_interval: Option<f64>,
    activate_tab: bool,
) -> Value {
    let filtered = filter_hosts(all_hosts, query);
    let packed = pack_rows_for_view(&filtered, cfg.layout_mode, view);
    let placed = collect_placed_cards(&packed, &filtered);

    let effective_zone = if focus_zone == FocusZone::Grid && !placed.is_empty() {
        FocusZone::Grid
    } else {
        FocusZone::Search
    };

    let idle_hint = match view {
        MonitorView::Gpu => "↓ Select a GPU card to inspect active jobs · ←→↑↓ move · ↩ SSH",
        MonitorView::System => {
            "↓ Select a server card to inspect CPU, RAM & disk · ←→↑↓ move · ↩ SSH"
        }
    };

    let (active_host, active_row_uid, detail_text, detail_active, ssh_btn_text, ssh_btn_enabled) =
        if effective_zone == FocusZone::Grid {
            let active_placed = placed
                .iter()
                .find(|p| p.host == requested_host)
                .or_else(|| placed.first());
            if let Some(p) = active_placed {
                let h = filtered[p.snap_idx];
                (
                    p.host.clone(),
                    p.row_uid.clone(),
                    host_detail_text(h, view),
                    true,
                    format!("SSH {} ↩", p.host),
                    true,
                )
            } else {
                (
                    String::new(),
                    String::new(),
                    idle_hint.to_string(),
                    false,
                    "Open SSH ↩".to_string(),
                    false,
                )
            }
        } else if all_hosts.is_empty() {
            (
                String::new(),
                String::new(),
                "No servers selected yet — click Servers (⌘E) to pick hosts from ~/.ssh/config or + SSH (⌘N).".to_string(),
                true,
                "Open SSH ↩".to_string(),
                false,
            )
        } else if filtered.is_empty() {
            (
                String::new(),
                String::new(),
                format!("No monitored servers match \"{}\".", query.trim()),
                true,
                "Open SSH ↩".to_string(),
                false,
            )
        } else {
            (
                String::new(),
                String::new(),
                idle_hint.to_string(),
                false,
                "Open SSH ↩".to_string(),
                false,
            )
        };

    let detail_lines_vec: Vec<String> = detail_text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(ToString::to_string)
        .collect();
    let detail_sig = detail_signature(&detail_lines_vec, detail_active);
    let target_win_h =
        compute_gpu_window_height(packed.len(), detail_lines_vec.len(), detail_active);
    let rows = match view {
        MonitorView::Gpu => build_dataview_rows(&packed, &filtered, &active_host, view),
        MonitorView::System => build_sys_dataview_rows(&packed, &filtered, &active_host),
    };

    let total_gpus: usize = all_hosts.iter().map(|h| h.gpus.len()).sum();
    let free_gpus: usize = all_hosts.iter().map(|h| h.free_gpu_count()).sum();
    let ok_hosts = all_hosts
        .iter()
        .filter(|h| h.status == HostStatus::Ok)
        .count();
    let total_hosts = all_hosts.len();

    let summary_text = if total_hosts == 0 {
        "No servers selected — click Servers (⌘E) to choose from ~/.ssh/config".to_string()
    } else if ok_hosts == 0 && daemon.map(|d| d.poll_in_flight).unwrap_or(false) {
        format!("Connecting to {} selected server(s)…", total_hosts)
    } else if view == MonitorView::System {
        let sys_hosts: Vec<&SystemMetrics> = all_hosts
            .iter()
            .filter(|h| h.status == HostStatus::Ok)
            .filter_map(|h| h.sys.as_ref())
            .collect();
        let avg_cpu = if sys_hosts.is_empty() {
            0.0
        } else {
            sys_hosts.iter().map(|s| s.cpu_pct).sum::<f32>() / sys_hosts.len() as f32
        };
        let total_mem_used: u64 = sys_hosts.iter().map(|s| s.mem_used_mib).sum();
        let total_mem_cap: u64 = sys_hosts.iter().map(|s| s.mem_total_mib).sum();
        let total_cores: u32 = sys_hosts.iter().map(|s| s.cpu_cores).sum();
        format!(
            "Avg CPU {:.0}% ({}c)  ·  RAM {}  ·  {}/{} online",
            avg_cpu,
            total_cores,
            fmt_vram_pair(total_mem_used, total_mem_cap),
            ok_hosts,
            total_hosts
        )
    } else {
        let cpu_only = all_hosts
            .iter()
            .filter(|h| h.status == HostStatus::Ok && h.gpus.is_empty() && h.sys.is_some())
            .count();
        let extra = if cpu_only > 0 {
            format!(" + {} CPU", cpu_only)
        } else {
            String::new()
        };
        format!(
            "{}/{} GPUs Free{}  ·  {}/{} online  ·  {} layout",
            free_gpus,
            total_gpus,
            extra,
            ok_hosts,
            total_hosts,
            cfg.layout_mode.label()
        )
    };

    let now_str = Local::now().format("%H:%M:%S");
    let status_text = if let Some(d) = daemon {
        let ttl_min = d.idle_ttl_secs / 60;
        let spin = if d.poll_in_flight { " · syncing" } else { "" };
        format!("{} · warm (auto-off {}m){}", now_str, ttl_min, spin)
    } else {
        format!("{} · idle", now_str)
    };

    let mut list_update = json!({
        "data": {
            "src": rows
        }
    });
    if !active_row_uid.is_empty() {
        list_update["data"]["select"] = json!(active_row_uid);
    }

    let mut ids = Map::new();
    ids.insert("headerSummary".into(), json!({ "text": summary_text }));
    ids.insert("statusLabel".into(), json!({ "text": status_text }));
    match view {
        MonitorView::Gpu => {
            ids.insert("gpuListWrap".into(), json!({ "hidden": false }));
            ids.insert("sysListWrap".into(), json!({ "hidden": true }));
            ids.insert("gpuList".into(), list_update);
        }
        MonitorView::System => {
            ids.insert("gpuListWrap".into(), json!({ "hidden": true }));
            ids.insert("sysListWrap".into(), json!({ "hidden": false }));
            ids.insert("sysList".into(), list_update);
        }
    }
    ids.insert(
        "openSshBtn".into(),
        json!({ "text": ssh_btn_text, "enabled": ssh_btn_enabled }),
    );

    let replace_detail = detail_sig != prev_detail_sig || activate_tab;
    let need_relayout = replace_detail || focus_target != FocusTarget::Keep;

    if activate_tab {
        let active_pill = json!({ "background": "controlAccentColor" });
        let muted_pill = json!({ "background": Value::Null });
        let active_btn = json!({
            "contenttintcolour": "#ffffff",
            "font": { "size": 12, "weight": "semibold" }
        });
        let muted_btn = json!({
            "contenttintcolour": "secondaryLabelColor",
            "font": { "size": 12, "weight": "medium" }
        });

        ids.insert("gpuPane".into(), json!({ "hidden": false }));
        ids.insert("sshPane".into(), json!({ "hidden": true }));
        ids.insert(
            "tabGpu".into(),
            if view == MonitorView::Gpu {
                active_pill.clone()
            } else {
                muted_pill.clone()
            },
        );
        ids.insert(
            "tabGpuBtn".into(),
            if view == MonitorView::Gpu {
                active_btn.clone()
            } else {
                muted_btn.clone()
            },
        );
        ids.insert(
            "tabSys".into(),
            if view == MonitorView::System {
                active_pill
            } else {
                muted_pill.clone()
            },
        );
        ids.insert(
            "tabSysBtn".into(),
            if view == MonitorView::System {
                active_btn
            } else {
                muted_btn.clone()
            },
        );
        ids.insert("tabSsh".into(), muted_pill);
        ids.insert("tabSshBtn".into(), muted_btn);
        ids.insert(
            "gpuSearchField".into(),
            json!({
                "placeholder": match view {
                    MonitorView::Gpu => "Filter server, GPU, user, or 'free'… (↓ select · ⌘1 GPU · ⌘2 Sys · ⌘3 SSH)",
                    MonitorView::System => "Filter server, CPU, RAM, disk, or 'high'… (↓ select · ⌘1 GPU · ⌘2 Sys · ⌘3 SSH)"
                }
            }),
        );
        ids.insert("manageTabBtn".into(), json!({ "text": "Servers" }));
        ids.insert("hideBtn".into(), json!({ "enabled": false }));
        ids.insert("copyBtn".into(), json!({ "enabled": false }));
        ids.insert("newWinBtn".into(), json!({ "enabled": false }));
    }

    match focus_target {
        FocusTarget::Search => {
            if let Some(obj) = ids.get_mut("gpuSearchField").and_then(Value::as_object_mut) {
                obj.insert("focus".into(), json!(true));
            } else {
                ids.insert("gpuSearchField".into(), json!({ "focus": true }));
            }
        }
        FocusTarget::Grid => {
            ids.insert("gpuFocusSink".into(), json!({ "focus": true }));
        }
        FocusTarget::Keep => {}
    }

    let mut update_obj = Map::new();
    if need_relayout {
        update_obj.insert("relayout".into(), json!(true));
    }
    update_obj.insert("ids".into(), Value::Object(ids));

    let mut vars = Map::new();
    if activate_tab {
        vars.insert("active_tab".into(), json!(view.as_tab()));
    }
    vars.insert("initialized".into(), json!("1"));
    vars.insert("selected_host".into(), json!(active_host));
    vars.insert("filter_query".into(), json!(query));
    vars.insert("focus_zone".into(), json!(effective_zone.as_str()));
    vars.insert("detail_height".into(), json!(detail_sig.to_string()));
    vars.insert("rack_height".into(), json!(target_win_h.to_string()));

    let mut action = json!({
        "variables": Value::Object(vars),
        "update": Value::Object(update_obj)
    });

    if replace_detail {
        action["replace"] = json!({
            "ids": {
                "detailCard": build_detail_card_component(&detail_lines_vec, detail_active)
            }
        });
    }

    if target_win_h != prev_win_h || activate_tab {
        action["window"] = json!({
            "resize": {
                "width": WINDOW_WIDTH,
                "height": target_win_h
            }
        });
    }

    if let Some(iv) = pulse_interval {
        action["pulse"] = json!({
            "interval": iv,
            "intervalmode": "delay"
        });
    }

    action
}

#[allow(clippy::too_many_arguments)]
pub async fn cmd_ui_poll(
    view: MonitorView,
    force_refresh: bool,
    selected_host: &str,
    query: &str,
    focus_zone_str: &str,
    prev_detail_h: u32,
    prev_rack_h: u32,
    activate_tab: bool,
    focus_search_on_activate: bool,
) -> Result<Value> {
    let expected_tab = view.as_tab();
    let expected_epoch: Option<u128> = if activate_tab {
        Some(record_ui_tab_state(expected_tab))
    } else if let Some((cur_tab, epoch)) = read_ui_tab_state() {
        if cur_tab != expected_tab {
            return Ok(json!({}));
        }
        Some(epoch)
    } else {
        None
    };

    let cfg = AppConfig::load()?;
    let focus_zone = if activate_tab {
        FocusZone::Search
    } else {
        FocusZone::parse(focus_zone_str)
    };
    let focus_target = if focus_search_on_activate {
        FocusTarget::Search
    } else {
        FocusTarget::Keep
    };

    if cfg.selected_hosts.is_empty() {
        return Ok(build_dashboard_action(
            &[],
            None,
            &cfg,
            view,
            "",
            query,
            focus_zone,
            focus_target,
            prev_detail_h,
            prev_rack_h,
            Some(0.0),
            activate_tab,
        ));
    }

    let wait_ms = if force_refresh { 3500 } else { 1200 };
    let resp = send_request(
        &IpcRequest::GetSnapshot {
            force_refresh,
            wait_ms,
        },
        true,
    )
    .await?;

    // Guard against stale in-flight polls overwriting a newly activated tab.
    if let Some((after_tab, after_epoch)) = read_ui_tab_state() {
        if after_tab != expected_tab {
            return Ok(json!({}));
        }
        if let Some(ep) = expected_epoch
            && after_epoch != ep
        {
            return Ok(json!({}));
        }
    }

    match resp {
        IpcResponse::Snapshot { hosts, daemon } => {
            let interval = if daemon.poll_in_flight {
                1.0
            } else {
                cfg.poll_interval_secs
            };
            Ok(build_dashboard_action(
                &hosts,
                Some(&daemon),
                &cfg,
                view,
                selected_host,
                query,
                focus_zone,
                focus_target,
                prev_detail_h,
                prev_rack_h,
                Some(interval),
                activate_tab,
            ))
        }
        IpcResponse::Error { message } => Ok(json!({
            "update": {
                "ids": {
                    "statusLabel": { "text": format!("Error: {}", message) }
                }
            }
        })),
        _ => Ok(json!({})),
    }
}

pub async fn cmd_ui_filter(
    view: MonitorView,
    query: &str,
    prev_detail_h: u32,
    prev_rack_h: u32,
) -> Result<Value> {
    let cfg = AppConfig::load()?;
    if cfg.selected_hosts.is_empty() {
        return Ok(build_dashboard_action(
            &[],
            None,
            &cfg,
            view,
            "",
            query,
            FocusZone::Search,
            FocusTarget::Keep,
            prev_detail_h,
            prev_rack_h,
            None,
            false,
        ));
    }
    let resp = send_request(
        &IpcRequest::GetSnapshot {
            force_refresh: false,
            wait_ms: 0,
        },
        true,
    )
    .await?;

    match resp {
        IpcResponse::Snapshot { hosts, daemon } => Ok(build_dashboard_action(
            &hosts,
            Some(&daemon),
            &cfg,
            view,
            "",
            query,
            FocusZone::Search,
            FocusTarget::Keep,
            prev_detail_h,
            prev_rack_h,
            None,
            false,
        )),
        _ => Ok(json!({})),
    }
}

pub async fn cmd_ui_nav(
    view: MonitorView,
    dir_str: &str,
    current_host: &str,
    query: &str,
    focus_zone_str: &str,
    prev_detail_h: u32,
    prev_rack_h: u32,
) -> Result<Value> {
    let Some(dir) = NavDir::parse(dir_str) else {
        return Ok(json!({}));
    };
    let cfg = AppConfig::load()?;
    if cfg.selected_hosts.is_empty() {
        return Ok(json!({}));
    }
    let resp = send_request(
        &IpcRequest::GetSnapshot {
            force_refresh: false,
            wait_ms: 0,
        },
        true,
    )
    .await?;

    let IpcResponse::Snapshot { hosts, daemon } = resp else {
        return Ok(json!({}));
    };
    let filtered = filter_hosts(&hosts, query);
    let packed = pack_rows_for_view(&filtered, cfg.layout_mode, view);
    let placed = collect_placed_cards(&packed, &filtered);
    let zone = FocusZone::parse(focus_zone_str);

    match navigate_2d(&placed, packed.len(), current_host, zone, dir) {
        NavOutcome::FocusSearch => Ok(build_dashboard_action(
            &hosts,
            Some(&daemon),
            &cfg,
            view,
            "",
            query,
            FocusZone::Search,
            FocusTarget::Search,
            prev_detail_h,
            prev_rack_h,
            None,
            false,
        )),
        NavOutcome::SelectHost(next_host) => Ok(build_dashboard_action(
            &hosts,
            Some(&daemon),
            &cfg,
            view,
            &next_host,
            query,
            FocusZone::Grid,
            FocusTarget::Grid,
            prev_detail_h,
            prev_rack_h,
            None,
            false,
        )),
        NavOutcome::Noop => Ok(json!({})),
    }
}

pub async fn cmd_ui_select(
    view: MonitorView,
    target_host: &str,
    query: &str,
    prev_detail_h: u32,
    prev_rack_h: u32,
) -> Result<Value> {
    let target = target_host.trim();
    if target.is_empty() {
        return Ok(json!({}));
    }
    let cfg = AppConfig::load()?;
    let resp = send_request(
        &IpcRequest::GetSnapshot {
            force_refresh: false,
            wait_ms: 0,
        },
        true,
    )
    .await?;

    let IpcResponse::Snapshot { hosts, daemon } = resp else {
        return Ok(json!({}));
    };
    Ok(build_dashboard_action(
        &hosts,
        Some(&daemon),
        &cfg,
        view,
        target,
        query,
        FocusZone::Grid,
        FocusTarget::Grid,
        prev_detail_h,
        prev_rack_h,
        None,
        false,
    ))
}

pub async fn cmd_ui_focus_search(
    view: MonitorView,
    query: &str,
    prev_detail_h: u32,
    prev_rack_h: u32,
) -> Result<Value> {
    let cfg = AppConfig::load()?;
    if cfg.selected_hosts.is_empty() {
        return Ok(json!({
            "variables": { "focus_zone": "search", "selected_host": "" },
            "update": { "ids": { "gpuSearchField": { "focus": true } } }
        }));
    }
    let resp = send_request(
        &IpcRequest::GetSnapshot {
            force_refresh: false,
            wait_ms: 0,
        },
        true,
    )
    .await?;

    match resp {
        IpcResponse::Snapshot { hosts, daemon } => Ok(build_dashboard_action(
            &hosts,
            Some(&daemon),
            &cfg,
            view,
            "",
            query,
            FocusZone::Search,
            FocusTarget::Search,
            prev_detail_h,
            prev_rack_h,
            None,
            false,
        )),
        _ => Ok(json!({
            "variables": { "focus_zone": "search", "selected_host": "" },
            "update": { "ids": { "gpuSearchField": { "focus": true } } }
        })),
    }
}

pub async fn cmd_ui_search_enter(
    view: MonitorView,
    query: &str,
    prev_detail_h: u32,
    prev_rack_h: u32,
) -> Result<Value> {
    let cfg = AppConfig::load()?;
    if cfg.selected_hosts.is_empty() {
        return Ok(json!({}));
    }
    let resp = send_request(
        &IpcRequest::GetSnapshot {
            force_refresh: false,
            wait_ms: 0,
        },
        true,
    )
    .await?;

    let IpcResponse::Snapshot { hosts, daemon } = resp else {
        return Ok(json!({}));
    };
    let filtered = filter_hosts(&hosts, query);
    let packed = pack_rows_for_view(&filtered, cfg.layout_mode, view);
    let placed = collect_placed_cards(&packed, &filtered);
    let Some(first) = placed.first() else {
        return Ok(json!({}));
    };

    if !query.trim().is_empty() {
        Ok(json!({
            "finish": {
                "variables": {
                    "ssh_action": "tab"
                },
                "args": [first.host]
            }
        }))
    } else {
        Ok(build_dashboard_action(
            &hosts,
            Some(&daemon),
            &cfg,
            view,
            &first.host,
            query,
            FocusZone::Grid,
            FocusTarget::Grid,
            prev_detail_h,
            prev_rack_h,
            None,
            false,
        ))
    }
}

fn ordered_hosts_for_picker(all_hosts: &[SshHostEntry], cfg: &AppConfig) -> Vec<SshHostEntry> {
    let mut selected_list = Vec::new();
    for sel in &cfg.selected_hosts {
        if let Some(entry) = all_hosts.iter().find(|h| &h.alias == sel) {
            selected_list.push(entry.clone());
        }
    }
    let mut unselected_list = Vec::new();
    for entry in all_hosts {
        if !cfg.is_selected(&entry.alias) {
            unselected_list.push(entry.clone());
        }
    }
    selected_list.extend(unselected_list);
    selected_list
}

fn build_server_picker_rows(all_hosts: &[SshHostEntry], cfg: &AppConfig) -> Vec<Value> {
    let ordered = ordered_hosts_for_picker(all_hosts, cfg);
    let mut rows = Vec::with_capacity(ordered.len());
    for h in ordered {
        let prio = cfg.priority_index(&h.alias);
        let endpoint = match (&h.user, &h.hostname, h.port) {
            (Some(u), Some(hn), Some(p)) if p != 22 => format!("{}@{}:{}", u, hn, p),
            (Some(u), Some(hn), _) => format!("{}@{}", u, hn),
            (None, Some(hn), Some(p)) if p != 22 => format!("{}:{}", hn, p),
            (None, Some(hn), _) => hn.clone(),
            _ => h.source_label.clone(),
        };
        let mut sub_parts = vec![endpoint];
        if let Some(ref pj) = h.proxy_jump {
            sub_parts.push(format!("via {}", pj));
        }
        if let Some(ref note) = h.note {
            sub_parts.push(truncate_chars(note, 42));
        }
        let sub_line = sub_parts.join("  ·  ");

        let (icon_name, icon_col, badge_text, badge_col) = if let Some(idx) = prio {
            (
                "checkmark.circle.fill",
                "systemGreenColor",
                format!("#{} ON", idx + 1),
                "systemGreenColor",
            )
        } else if h.is_git_host {
            (
                "circle",
                "secondaryLabelColor",
                "git".to_string(),
                "secondaryLabelColor",
            )
        } else {
            (
                "circle",
                "secondaryLabelColor",
                "off".to_string(),
                "secondaryLabelColor",
            )
        };

        rows.push(json!({
            "uid": h.alias,
            "host": h.alias,
            "match": format!(
                "{} {} {} {}",
                h.alias,
                sub_line,
                h.source_label,
                if prio.is_some() { "monitored selected on" } else { "off" }
            ),
            "chkIcon.image": {
                "type": "symbol",
                "src": icon_name,
                "size": { "width": 16 }
            },
            "chkIcon.contenttintcolour": icon_col,
            "aliasLabel.text": h.alias,
            "endpointLabel.text": sub_line,
            "badgeLabel.text": badge_text,
            "badgeLabel.colour": badge_col
        }));
    }
    rows
}

fn layout_btn_label(mode: LayoutMode) -> String {
    match mode {
        LayoutMode::Optimal => "Layout: Optimal".to_string(),
        LayoutMode::Priority => "Layout: Priority".to_string(),
    }
}

pub fn cmd_ui_servers_open() -> Result<Value> {
    let cfg = AppConfig::load()?;
    let hosts = discover_ssh_hosts()?;
    let rows = build_server_picker_rows(&hosts, &cfg);
    let audit = audit_ssh_security().ok();
    let audit_line = match audit {
        Some(a) if a.ok => format!("Security OK ({}/{})", a.ssh_dir_mode, a.ssh_config_mode),
        Some(a) => format!("Warn: {}", a.issues.join("; ")),
        None => String::new(),
    };

    let selected_count = hosts.iter().filter(|h| cfg.is_selected(&h.alias)).count();

    Ok(json!({
        "sheet": {
            "id": "serversSheet",
            "closeonescape": true,
            "root": {
                "type": "view",
                "layout": "border",
                "padding": 16,
                "spacing": 10,
                "constraints": { "size": { "width": 660, "height": 450 } },
                "shortcuts": [
                    {
                        "shortcut": "↑",
                        "action": { "type": "function", "src": "serversList", "args": "selectup" }
                    },
                    {
                        "shortcut": "↓",
                        "action": { "type": "function", "src": "serversList", "args": "selectdown" }
                    }
                ],
                "components": [
                    {
                        "constraints": { "region": "top" },
                        "type": "view",
                        "layout": "inline",
                        "direction": "vertical",
                        "spacing": 8,
                        "components": [
                            {
                                "type": "view",
                                "layout": "border",
                                "components": [
                                    {
                                        "constraints": { "region": "left" },
                                        "type": "label",
                                        "text": "Monitored Servers & Layout",
                                        "font": { "size": 16, "weight": "semibold" }
                                    },
                                    {
                                        "constraints": { "region": "right", "position": "centre" },
                                        "id": "serversCountLabel",
                                        "type": "label",
                                        "text": format!("{} selected / {} hosts · {} · {}", selected_count, hosts.len(), cfg.layout_mode.label(), audit_line),
                                        "colour": "secondaryLabelColor",
                                        "font": { "size": 11 }
                                    }
                                ]
                            },
                            {
                                "id": "serversFilter",
                                "type": "textfield",
                                "placeholder": "Filter SSH hosts… (↑↓ move · ↩ toggle · ▲▼ priority order · Esc done)",
                                "focus": true,
                                "textinsets": { "horizontal": 8, "vertical": 5 },
                                "events": [
                                    {
                                        "triggers": "changed",
                                        "action": { "type": "function", "src": "serversList", "args": "filterdata" }
                                    },
                                    {
                                        "triggers": "actioned",
                                        "action": {
                                            "type": "script",
                                            "src": "./srvmon-run.sh",
                                            "args": ["ui-server-toggle", "{value:serversList.selected.host}"]
                                        }
                                    }
                                ]
                            }
                        ]
                    },
                    {
                        "constraints": { "region": "centre" },
                        "id": "serversList",
                        "type": "dataview",
                        "placeholder": "No SSH hosts found in ~/.ssh/config",
                        "spacing": 2,
                        "cell": {
                            "height": 42,
                            "init": {
                                "srvCellBg.background": null,
                                "aliasLabel.colour": "labelColor",
                                "endpointLabel.colour": "secondaryLabelColor"
                            },
                            "selected": {
                                "srvCellBg.background": "alfredSelectedResultBackgroundColor",
                                "aliasLabel.colour": "alfredSelectedResultTextColor"
                            },
                            "root": {
                                "id": "srvCellBg",
                                "type": "view",
                                "layout": "border",
                                "padding": 6,
                                "spacing": 10,
                                "cornerradius": 6,
                                "components": [
                                    {
                                        "constraints": { "region": "left", "position": "centre", "size": 20 },
                                        "id": "chkIcon",
                                        "type": "imageview"
                                    },
                                    {
                                        "constraints": { "region": "centre", "position": "centre", "stretch": "horizontal" },
                                        "type": "view",
                                        "layout": "inline",
                                        "direction": "vertical",
                                        "spacing": 2,
                                        "components": [
                                            {
                                                "id": "aliasLabel",
                                                "type": "label",
                                                "font": { "size": 13, "weight": "semibold" }
                                            },
                                            {
                                                "id": "endpointLabel",
                                                "type": "label",
                                                "font": { "size": 11 },
                                                "colour": "secondaryLabelColor"
                                            }
                                        ]
                                    },
                                    {
                                        "constraints": { "region": "right", "position": "centre" },
                                        "id": "badgeLabel",
                                        "type": "label",
                                        "font": { "size": 11, "weight": "medium", "monospaced": "digits" },
                                        "textalign": "right"
                                    }
                                ]
                            }
                        },
                        "events": [
                            {
                                "triggers": ["actioned", "doubleclicked"],
                                "action": {
                                    "type": "script",
                                    "src": "./srvmon-run.sh",
                                    "args": ["ui-server-toggle", "{value:serversList.selected.host}"]
                                }
                            }
                        ],
                        "data": {
                            "type": "basic",
                            "filter": {
                                "type": "basic",
                                "args": "match",
                                "match": "{value:serversFilter.text}"
                            },
                            "src": rows
                        }
                    },
                    {
                        "constraints": { "region": "bottom" },
                        "type": "view",
                        "layout": "border",
                        "spacing": 8,
                        "components": [
                            {
                                "constraints": { "region": "left", "position": "centre" },
                                "type": "view",
                                "layout": "inline",
                                "direction": "horizontal",
                                "spacing": 6,
                                "components": [
                                    {
                                        "id": "layoutModeBtn",
                                        "type": "button",
                                        "text": layout_btn_label(cfg.layout_mode),
                                        "events": [
                                            {
                                                "triggers": "actioned",
                                                "action": {
                                                    "type": "script",
                                                    "src": "./srvmon-run.sh",
                                                    "args": ["ui-layout-toggle"]
                                                }
                                            }
                                        ]
                                    },
                                    {
                                        "type": "button",
                                        "text": "▲",
                                        "events": [
                                            {
                                                "triggers": "actioned",
                                                "action": {
                                                    "type": "script",
                                                    "src": "./srvmon-run.sh",
                                                    "args": ["ui-server-move", "{value:serversList.selected.host}", "up"]
                                                }
                                            }
                                        ]
                                    },
                                    {
                                        "type": "button",
                                        "text": "▼",
                                        "events": [
                                            {
                                                "triggers": "actioned",
                                                "action": {
                                                    "type": "script",
                                                    "src": "./srvmon-run.sh",
                                                    "args": ["ui-server-move", "{value:serversList.selected.host}", "down"]
                                                }
                                            }
                                        ]
                                    }
                                ]
                            },
                            {
                                "constraints": { "region": "right" },
                                "type": "view",
                                "layout": "inline",
                                "direction": "horizontal",
                                "spacing": 6,
                                "components": [
                                    {
                                        "type": "button",
                                        "text": "Toggle",
                                        "events": [
                                            {
                                                "triggers": "actioned",
                                                "action": {
                                                    "type": "script",
                                                    "src": "./srvmon-run.sh",
                                                    "args": ["ui-server-toggle", "{value:serversList.selected.host}"]
                                                }
                                            }
                                        ]
                                    },
                                    {
                                        "type": "button",
                                        "text": "Done",
                                        "events": [
                                            {
                                                "triggers": "actioned",
                                                "action": {
                                                    "type": "json",
                                                    "src": {
                                                        "sheet": { "close": "serversSheet" },
                                                        "pulse": { "now": true, "interval": 2.5, "intervalmode": "delay" }
                                                    }
                                                }
                                            }
                                        ]
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        }
    }))
}

fn build_servers_sheet_refresh(
    cfg: &AppConfig,
    all_hosts: &[SshHostEntry],
    keep_select: &str,
) -> Value {
    let rows = build_server_picker_rows(all_hosts, cfg);
    let selected_count = all_hosts
        .iter()
        .filter(|h| cfg.is_selected(&h.alias))
        .count();
    let mut list_update = json!({ "data": { "src": rows } });
    if !keep_select.is_empty() {
        list_update["data"]["select"] = json!(keep_select);
    }

    json!({
        "update": {
            "ids": {
                "serversCountLabel": {
                    "text": format!("{} selected / {} hosts · {}", selected_count, all_hosts.len(), cfg.layout_mode.label())
                },
                "layoutModeBtn": {
                    "text": layout_btn_label(cfg.layout_mode)
                },
                "serversList": list_update
            }
        },
        "pulse": {
            "now": true,
            "interval": if cfg.selected_hosts.is_empty() { 0.0 } else { cfg.poll_interval_secs },
            "intervalmode": "delay"
        }
    })
}

pub async fn cmd_ui_server_toggle(host: &str) -> Result<Value> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    validate_host_alias(trimmed)?;

    let mut cfg = AppConfig::load()?;
    cfg.toggle_host(trimmed);
    cfg.save()?;

    let all_hosts = discover_ssh_hosts()?;
    if !cfg.selected_hosts.is_empty() {
        let _ = send_request(
            &IpcRequest::GetSnapshot {
                force_refresh: false,
                wait_ms: 0,
            },
            true,
        )
        .await;
    }

    Ok(build_servers_sheet_refresh(&cfg, &all_hosts, trimmed))
}

pub fn cmd_ui_server_move(host: &str, dir: &str) -> Result<Value> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    validate_host_alias(trimmed)?;
    let delta: isize = match dir.trim().to_ascii_lowercase().as_str() {
        "up" => -1,
        "down" => 1,
        _ => return Ok(json!({})),
    };

    let mut cfg = AppConfig::load()?;
    if cfg.move_host(trimmed, delta) {
        cfg.save()?;
    }
    let all_hosts = discover_ssh_hosts()?;
    Ok(build_servers_sheet_refresh(&cfg, &all_hosts, trimmed))
}

pub fn cmd_ui_layout_toggle() -> Result<Value> {
    let mut cfg = AppConfig::load()?;
    cfg.layout_mode = cfg.layout_mode.toggle();
    cfg.save()?;
    let all_hosts = discover_ssh_hosts()?;
    Ok(build_servers_sheet_refresh(&cfg, &all_hosts, ""))
}

pub fn cmd_ui_add_open() -> Value {
    let default_user = std::env::var("USER").unwrap_or_default();
    json!({
        "sheet": {
            "id": "addSshSheet",
            "closeonescape": true,
            "root": {
                "type": "view",
                "layout": "border",
                "padding": 16,
                "spacing": 12,
                "constraints": { "size": { "width": 540, "height": 380 } },
                "components": [
                    {
                        "constraints": { "region": "top" },
                        "type": "view",
                        "layout": "inline",
                        "direction": "vertical",
                        "spacing": 4,
                        "components": [
                            {
                                "type": "label",
                                "text": "Add SSH Server",
                                "font": { "size": 16, "weight": "semibold" }
                            },
                            {
                                "type": "label",
                                "text": "Saved cleanly to ~/.ssh/config.d/srvmon.conf (mode 0600, no plaintext passwords)",
                                "font": { "size": 11 },
                                "colour": "secondaryLabelColor"
                            }
                        ]
                    },
                    {
                        "constraints": { "region": "centre" },
                        "type": "view",
                        "layout": "form",
                        "spacing": 8,
                        "components": [
                            { "type": "label", "text": "Host Alias:", "constraints": { "position": "right" } },
                            { "id": "addAlias", "type": "textfield", "placeholder": "e.g. gpu-node-1", "focus": true },

                            { "type": "label", "text": "HostName / IP:", "constraints": { "position": "right" } },
                            { "id": "addHostname", "type": "textfield", "placeholder": "e.g. 192.0.2.10" },

                            { "type": "label", "text": "User:", "constraints": { "position": "right" } },
                            { "id": "addUser", "type": "textfield", "text": default_user, "placeholder": "username" },

                            { "type": "label", "text": "Port:", "constraints": { "position": "right" } },
                            { "id": "addPort", "type": "textfield", "text": "22", "placeholder": "22" },

                            { "type": "label", "text": "IdentityFile:", "constraints": { "position": "right" } },
                            { "id": "addIdentity", "type": "textfield", "placeholder": "optional (e.g. ~/.ssh/id_ed25519)" },

                            { "type": "label", "text": "ProxyJump:", "constraints": { "position": "right" } },
                            { "id": "addProxyJump", "type": "textfield", "placeholder": "optional (e.g. bastion)" },

                            {},
                            {
                                "id": "addTrustKey",
                                "type": "checkbox",
                                "text": "Scan & record host key in ~/.ssh/known_hosts (TOFU)",
                                "checked": true
                            },

                            {},
                            {
                                "id": "addMonitorNow",
                                "type": "checkbox",
                                "text": "Enable server monitoring immediately",
                                "checked": true
                            }
                        ]
                    },
                    {
                        "constraints": { "region": "bottom" },
                        "type": "view",
                        "layout": "inline",
                        "direction": "vertical",
                        "spacing": 8,
                        "components": [
                            {
                                "id": "addStatusLabel",
                                "type": "label",
                                "text": "Tip: Click 'Check Key' first to inspect the server's SHA256 fingerprint.",
                                "font": { "size": 11 },
                                "colour": "secondaryLabelColor",
                                "linebreak": "wordwrap"
                            },
                            {
                                "type": "view",
                                "layout": "border",
                                "components": [
                                    {
                                        "constraints": { "region": "left" },
                                        "type": "button",
                                        "text": "Check Key",
                                        "events": [
                                            {
                                                "triggers": "actioned",
                                                "action": {
                                                    "type": "script",
                                                    "async": true,
                                                    "src": "./srvmon-run.sh",
                                                    "args": [
                                                        "ui-add-check",
                                                        "{value:addHostname.text}",
                                                        "{value:addPort.text}",
                                                        "{value:addProxyJump.text}"
                                                    ]
                                                }
                                            }
                                        ]
                                    },
                                    {
                                        "constraints": { "region": "right" },
                                        "type": "view",
                                        "layout": "inline",
                                        "direction": "horizontal",
                                        "spacing": 8,
                                        "components": [
                                            {
                                                "type": "button",
                                                "text": "Cancel",
                                                "events": [
                                                    {
                                                        "triggers": "actioned",
                                                        "action": {
                                                            "type": "json",
                                                            "src": { "sheet": { "close": "addSshSheet" } }
                                                        }
                                                    }
                                                ]
                                            },
                                            {
                                                "type": "button",
                                                "text": "Save & Monitor",
                                                "events": [
                                                    {
                                                        "triggers": "actioned",
                                                        "action": {
                                                            "type": "script",
                                                            "async": true,
                                                            "src": "./srvmon-run.sh",
                                                            "args": [
                                                                "ui-add-save",
                                                                "{value:addAlias.text}",
                                                                "{value:addHostname.text}",
                                                                "{value:addUser.text}",
                                                                "{value:addPort.text}",
                                                                "{value:addIdentity.text}",
                                                                "{value:addProxyJump.text}",
                                                                "{value:addTrustKey.checked}",
                                                                "{value:addMonitorNow.checked}"
                                                            ]
                                                        }
                                                    }
                                                ]
                                            }
                                        ]
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        }
    })
}

pub fn cmd_ui_add_check(hostname: &str, port_str: &str, proxy_jump: &str) -> Value {
    let port = match validate_port(port_str) {
        Ok(p) => p,
        Err(e) => {
            return json!({
                "update": {
                    "ids": {
                        "addStatusLabel": {
                            "text": format!("Invalid port: {}", e),
                            "colour": "systemRedColor"
                        }
                    }
                }
            });
        }
    };
    let pj = match validate_proxy_jump(proxy_jump) {
        Ok(p) => p,
        Err(e) => {
            return json!({
                "update": {
                    "ids": {
                        "addStatusLabel": {
                            "text": format!("Invalid ProxyJump: {}", e),
                            "colour": "systemRedColor"
                        }
                    }
                }
            });
        }
    };

    match scan_host_key(hostname.trim(), port, pj.as_deref()) {
        Ok(scan) => {
            let fp = scan
                .fingerprints
                .first()
                .cloned()
                .unwrap_or_else(|| "Host key received".to_string());
            json!({
                "update": {
                    "ids": {
                        "addStatusLabel": {
                            "text": format!("Verified reachable · {}", fp),
                            "colour": "systemGreenColor"
                        }
                    }
                }
            })
        }
        Err(e) => json!({
            "update": {
                "ids": {
                    "addStatusLabel": {
                        "text": format!("Scan failed: {}", e),
                        "colour": "systemOrangeColor"
                    }
                }
            }
        }),
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn cmd_ui_add_save(
    alias: &str,
    hostname: &str,
    user: &str,
    port_str: &str,
    identity_file: &str,
    proxy_jump: &str,
    trust_key: bool,
    monitor_now: bool,
) -> Value {
    let parsed = (|| -> Result<(AddSshHostRequest, String)> {
        let port = validate_port(port_str)?;
        let idf = validate_identity_file(identity_file)?;
        let pj = validate_proxy_jump(proxy_jump)?;
        let req = AddSshHostRequest {
            alias: alias.trim().to_string(),
            hostname: hostname.trim().to_string(),
            user: user.trim().to_string(),
            port,
            identity_file: idf,
            proxy_jump: pj,
            trust_host_key: trust_key,
        };
        let msg = add_ssh_host(&req)?;
        Ok((req, msg))
    })();

    match parsed {
        Ok((req, msg)) => {
            let mut cfg = AppConfig::load().unwrap_or_default();
            if monitor_now {
                cfg.enable_host(&req.alias);
                let _ = cfg.save();
                let _ = send_request(
                    &IpcRequest::GetSnapshot {
                        force_refresh: true,
                        wait_ms: 0,
                    },
                    true,
                )
                .await;
            }
            json!({
                "sheet": { "close": "addSshSheet" },
                "update": {
                    "ids": {
                        "statusLabel": { "text": msg }
                    }
                },
                "pulse": {
                    "now": true,
                    "interval": cfg.poll_interval_secs,
                    "intervalmode": "delay"
                }
            })
        }
        Err(e) => json!({
            "update": {
                "ids": {
                    "addStatusLabel": {
                        "text": format!("Error: {}", e),
                        "colour": "systemRedColor"
                    }
                }
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_host(name: &str, n_gpus: usize) -> HostGpuSnapshot {
        let gpus = (0..n_gpus)
            .map(|i| GpuInfo {
                index: i as u32,
                uuid: format!("GPU-{}-{}", name, i),
                name: "NVIDIA RTX A6000".to_string(),
                short_name: "RTX A6000".to_string(),
                memory_used_mib: 0,
                memory_total_mib: 49140,
                utilization_gpu: Some(0),
                temperature_c: Some(35),
                power_draw_w: Some(25.0),
                power_limit_w: Some(300.0),
                processes: Vec::new(),
            })
            .collect();
        HostGpuSnapshot {
            host: name.to_string(),
            status: HostStatus::Ok,
            gpus,
            sys: None,
            latency_ms: 10,
            fetched_at_epoch: 0,
            error: None,
        }
    }

    #[test]
    fn optimal_packs_four_2gpu_servers_into_one_row() {
        let hosts = [
            mock_host("a", 2),
            mock_host("b", 2),
            mock_host("c", 2),
            mock_host("d", 2),
        ];
        let refs: Vec<&HostGpuSnapshot> = hosts.iter().collect();
        let rows = pack_rows(&refs, LayoutMode::Optimal);
        assert_eq!(rows.len(), 1);
        let placed = collect_placed_cards(&rows, &refs);
        assert_eq!(
            placed
                .iter()
                .map(|p| (p.row, p.col, p.colspan))
                .collect::<Vec<_>>(),
            vec![(0, 0, 2), (0, 2, 2), (0, 4, 2), (0, 6, 2)]
        );
    }

    #[test]
    fn optimal_packs_4gpu_and_two_2gpu_on_same_row() {
        let hosts = [mock_host("s2a", 2), mock_host("s4", 4), mock_host("s2b", 2)];
        let refs: Vec<&HostGpuSnapshot> = hosts.iter().collect();
        let rows = pack_rows(&refs, LayoutMode::Optimal);
        assert_eq!(rows.len(), 1);
        let placed = collect_placed_cards(&rows, &refs);
        assert_eq!(
            placed
                .iter()
                .map(|p| (p.host.as_str(), p.col, p.colspan))
                .collect::<Vec<_>>(),
            vec![("s4", 0, 4), ("s2a", 4, 2), ("s2b", 6, 2)]
        );
    }

    #[test]
    fn priority_mode_preserves_exact_user_order() {
        let hosts = [
            mock_host("s2a", 2),
            mock_host("s2b", 2),
            mock_host("s4", 4),
            mock_host("s8", 8),
        ];
        let refs: Vec<&HostGpuSnapshot> = hosts.iter().collect();
        let rows = pack_rows(&refs, LayoutMode::Priority);
        assert_eq!(rows.len(), 2);
        let placed = collect_placed_cards(&rows, &refs);
        assert_eq!(
            placed
                .iter()
                .map(|p| (p.host.as_str(), p.row, p.col, p.colspan))
                .collect::<Vec<_>>(),
            vec![
                ("s2a", 0, 0, 2),
                ("s2b", 0, 2, 2),
                ("s4", 0, 4, 4),
                ("s8", 1, 0, 8),
            ]
        );
    }

    #[test]
    fn navigates_2d_across_individual_cards() {
        let hosts = [
            mock_host("big", 8),
            mock_host("mid", 4),
            mock_host("q1", 2),
            mock_host("q2", 2),
        ];
        let refs: Vec<&HostGpuSnapshot> = hosts.iter().collect();
        let rows = pack_rows(&refs, LayoutMode::Optimal);
        let placed = collect_placed_cards(&rows, &refs);
        assert_eq!(
            navigate_2d(&placed, rows.len(), "", FocusZone::Search, NavDir::Down),
            NavOutcome::SelectHost("big".to_string())
        );
        assert_eq!(
            navigate_2d(&placed, rows.len(), "big", FocusZone::Grid, NavDir::Up),
            NavOutcome::FocusSearch
        );
        assert_eq!(
            navigate_2d(&placed, rows.len(), "mid", FocusZone::Grid, NavDir::Right),
            NavOutcome::SelectHost("q1".to_string())
        );
        assert_eq!(
            navigate_2d(&placed, rows.len(), "q1", FocusZone::Grid, NavDir::Right),
            NavOutcome::SelectHost("q2".to_string())
        );
        assert_eq!(
            navigate_2d(&placed, rows.len(), "q2", FocusZone::Grid, NavDir::Left),
            NavOutcome::SelectHost("q1".to_string())
        );
        assert_eq!(
            navigate_2d(&placed, rows.len(), "q1", FocusZone::Grid, NavDir::Up),
            NavOutcome::SelectHost("big".to_string())
        );
    }

    #[test]
    fn detail_card_and_window_height_scale_cleanly() {
        let h_hint = compute_gpu_window_height(4, 1, false);
        let h_2line = compute_gpu_window_height(4, 2, true);
        let h_4line = compute_gpu_window_height(4, 4, true);
        let h_1row = compute_gpu_window_height(1, 1, false);
        assert_eq!(
            h_4line - h_2line,
            2 * (DETAIL_LINE_HEIGHT + DETAIL_LINE_SPACING)
        );
        assert!(h_hint < h_2line);
        assert!(h_1row < h_hint);
    }

    #[test]
    fn system_view_packs_two_4col_cards_per_row() {
        let hosts = [mock_host("a", 8), mock_host("b", 4), mock_host("c", 2)];
        let refs: Vec<&HostGpuSnapshot> = hosts.iter().collect();
        let rows = pack_rows_for_view(&refs, LayoutMode::Optimal, MonitorView::System);
        assert_eq!(rows.len(), 2);
        let placed = collect_placed_cards(&rows, &refs);
        assert_eq!(
            placed
                .iter()
                .map(|p| (p.host.as_str(), p.row, p.col, p.colspan))
                .collect::<Vec<_>>(),
            vec![("a", 0, 0, 4), ("b", 0, 4, 4), ("c", 1, 0, 4)]
        );
    }
}
