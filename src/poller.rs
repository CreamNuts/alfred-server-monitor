use crate::config::{control_dir, ensure_private_dir};
use crate::nvidia::{HostGpuSnapshot, HostStatus, REMOTE_GPU_CMD, parse_full_telemetry};
use crate::ssh_config::validate_host_alias;
use chrono::Utc;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::process::Command;

fn control_path_arg() -> Result<String, String> {
    let dir = control_dir().map_err(|e| e.to_string())?;
    ensure_private_dir(&dir).map_err(|e| e.to_string())?;
    Ok(format!("{}/%C", dir.display()))
}

pub async fn poll_host(host: &str, connect_timeout_secs: u64) -> HostGpuSnapshot {
    let started = Instant::now();
    let now_epoch = Utc::now().timestamp();

    if let Err(e) = validate_host_alias(host) {
        return HostGpuSnapshot {
            host: host.to_string(),
            status: HostStatus::Error,
            gpus: Vec::new(),
            sys: None,
            latency_ms: 0,
            fetched_at_epoch: now_epoch,
            error: Some(format!("Invalid host alias: {}", e)),
        };
    }

    let cpath = match control_path_arg() {
        Ok(p) => p,
        Err(e) => {
            return HostGpuSnapshot {
                host: host.to_string(),
                status: HostStatus::Error,
                gpus: Vec::new(),
                sys: None,
                latency_ms: 0,
                fetched_at_epoch: now_epoch,
                error: Some(e),
            };
        }
    };

    let mut cmd = Command::new("/usr/bin/ssh");
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            &format!("ConnectTimeout={}", connect_timeout_secs),
            "-o",
            "ServerAliveInterval=30",
            "-o",
            "ServerAliveCountMax=2",
            "-o",
            "ControlMaster=auto",
            "-o",
            &format!("ControlPath={}", cpath),
            "-o",
            "ControlPersist=600",
            "-T",
            "-n",
            "--",
            host,
            REMOTE_GPU_CMD,
        ]);

    let hard_timeout = Duration::from_secs(connect_timeout_secs.saturating_add(4));
    let result = tokio::time::timeout(hard_timeout, cmd.output()).await;
    let latency_ms = started.elapsed().as_millis() as u64;
    let fetched_at_epoch = Utc::now().timestamp();

    let output = match result {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            return HostGpuSnapshot {
                host: host.to_string(),
                status: HostStatus::Error,
                gpus: Vec::new(),
                sys: None,
                latency_ms,
                fetched_at_epoch,
                error: Some(format!("Failed to run ssh: {}", e)),
            };
        }
        Err(_) => {
            return HostGpuSnapshot {
                host: host.to_string(),
                status: HostStatus::Offline,
                gpus: Vec::new(),
                sys: None,
                latency_ms,
                fetched_at_epoch,
                error: Some(format!("SSH timed out after {}s", hard_timeout.as_secs())),
            };
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        let lower = stderr.to_ascii_lowercase();
        let (status, msg) = if lower.contains("remote host identification has changed")
            || lower.contains("host key verification failed")
        {
            (
                HostStatus::HostKeyError,
                "Host key verification failed (check ~/.ssh/known_hosts)".to_string(),
            )
        } else if lower.contains("permission denied") {
            (
                HostStatus::AuthError,
                "SSH authentication failed (key not loaded or rejected)".to_string(),
            )
        } else if lower.contains("nvidia-smi")
            && (lower.contains("not found") || lower.contains("command not found"))
        {
            (
                HostStatus::NoGpu,
                "nvidia-smi not found (no NVIDIA GPU)".to_string(),
            )
        } else if lower.contains("timed out")
            || lower.contains("connection refused")
            || lower.contains("no route to host")
            || lower.contains("could not resolve hostname")
            || lower.contains("network is unreachable")
        {
            (
                HostStatus::Offline,
                first_meaningful_line(&stderr).unwrap_or_else(|| "Host unreachable".to_string()),
            )
        } else if stdout.contains("NVIDIA-SMI has failed")
            || lower.contains("nvidia-smi has failed")
        {
            (HostStatus::NoGpu, "NVIDIA driver unavailable".to_string())
        } else {
            (
                HostStatus::Error,
                first_meaningful_line(&stderr)
                    .or_else(|| first_meaningful_line(&stdout))
                    .unwrap_or_else(|| format!("Exit code {:?}", output.status.code())),
            )
        };

        return HostGpuSnapshot {
            host: host.to_string(),
            status,
            gpus: Vec::new(),
            sys: None,
            latency_ms,
            fetched_at_epoch,
            error: Some(msg),
        };
    }

    let (gpus, sys) = parse_full_telemetry(&stdout);
    if gpus.is_empty() && sys.is_none() {
        return HostGpuSnapshot {
            host: host.to_string(),
            status: HostStatus::NoGpu,
            gpus,
            sys,
            latency_ms,
            fetched_at_epoch,
            error: Some("No GPU or system metrics reported".to_string()),
        };
    }

    HostGpuSnapshot {
        host: host.to_string(),
        status: HostStatus::Ok,
        gpus,
        sys,
        latency_ms,
        fetched_at_epoch,
        error: None,
    }
}

pub async fn close_control_master(host: &str) {
    if validate_host_alias(host).is_err() {
        return;
    }
    let Ok(cpath) = control_path_arg() else {
        return;
    };
    let mut cmd = Command::new("/usr/bin/ssh");
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "-O",
            "exit",
            "-o",
            &format!("ControlPath={}", cpath),
            "--",
            host,
        ]);
    let _ = tokio::time::timeout(Duration::from_secs(2), cmd.status()).await;
}

fn first_meaningful_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("Warning: Permanently added"))
        .map(String::from)
}
