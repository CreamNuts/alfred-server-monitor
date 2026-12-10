use crate::config::{AppConfig, control_dir, ensure_private_dir, runtime_dir, socket_path};
use crate::ipc::{DaemonMeta, IpcRequest, IpcResponse};
use crate::nvidia::{HostGpuSnapshot, HostStatus};
use crate::poller::{close_control_master, poll_host};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command as StdCommand, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Notify, RwLock};

struct DaemonState {
    snapshots: HashMap<String, HostGpuSnapshot>,
    tracked_hosts: HashSet<String>,
    in_flight: bool,
    last_poll_completed: Option<Instant>,
    last_activity: Instant,
    started_at: Instant,
    shutting_down: bool,
}

impl DaemonState {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            snapshots: HashMap::new(),
            tracked_hosts: HashSet::new(),
            in_flight: false,
            last_poll_completed: None,
            last_activity: now,
            started_at: now,
            shutting_down: false,
        }
    }
}

fn peer_is_same_uid(stream: &UnixStream) -> bool {
    use std::os::unix::io::AsRawFd;
    let fd = stream.as_raw_fd();
    let mut euid: libc::uid_t = 0;
    let mut egid: libc::gid_t = 0;
    let rc = unsafe { libc::getpeereid(fd, &mut euid, &mut egid) };
    if rc != 0 {
        return false;
    }
    let my_uid = unsafe { libc::geteuid() };
    euid == my_uid
}

pub async fn run_daemon() -> Result<()> {
    let rdir = runtime_dir()?;
    ensure_private_dir(&rdir)?;
    let cdir = control_dir()?;
    ensure_private_dir(&cdir)?;

    let sock = socket_path()?;
    if sock.exists() {
        // Another live daemon already owns the socket? Exit quietly.
        if StdUnixStream::connect(&sock).is_ok() {
            return Ok(());
        }
        let _ = fs::remove_file(&sock);
    }

    // Atomically create Unix domain socket with 0600 permissions (no TOCTOU window).
    let prev_umask = unsafe { libc::umask(0o077) };
    let bind_res = UnixListener::bind(&sock);
    unsafe { libc::umask(prev_umask) };
    let listener = match bind_res {
        Ok(l) => l,
        Err(_) => {
            // Lost race with a concurrent auto-spawn; exit quietly.
            return Ok(());
        }
    };

    let state = Arc::new(RwLock::new(DaemonState::new()));
    let poll_done = Arc::new(Notify::new());
    let shutdown_notify = Arc::new(Notify::new());

    // Idle TTL reaper task
    {
        let state = Arc::clone(&state);
        let shutdown_notify = Arc::clone(&shutdown_notify);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(15));
            loop {
                interval.tick().await;
                let cfg = AppConfig::load().unwrap_or_default();
                let ttl = Duration::from_secs(cfg.idle_ttl_secs.max(60));
                let expired = {
                    let st = state.read().await;
                    st.shutting_down || st.last_activity.elapsed() >= ttl
                };
                if expired {
                    shutdown_notify.notify_one();
                    break;
                }
            }
        });
    }

    // Signal handler (SIGTERM / SIGINT)
    {
        let shutdown_notify = Arc::clone(&shutdown_notify);
        tokio::spawn(async move {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{SignalKind, signal};
                if let (Ok(mut term), Ok(mut int)) = (
                    signal(SignalKind::terminate()),
                    signal(SignalKind::interrupt()),
                ) {
                    tokio::select! {
                        _ = term.recv() => {},
                        _ = int.recv() => {},
                    }
                    shutdown_notify.notify_one();
                }
            }
        });
    }

    loop {
        tokio::select! {
            _ = shutdown_notify.notified() => {
                break;
            }
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                if !peer_is_same_uid(&stream) {
                    continue;
                }
                let state = Arc::clone(&state);
                let poll_done = Arc::clone(&poll_done);
                let shutdown_notify = Arc::clone(&shutdown_notify);
                tokio::spawn(async move {
                    let _ = handle_client(stream, state, poll_done, shutdown_notify).await;
                });
            }
        }
    }

    // Graceful teardown: close all ControlMaster sockets and unlink Unix socket
    let hosts_to_close: Vec<String> = {
        let mut st = state.write().await;
        st.shutting_down = true;
        st.snapshots.clear();
        st.tracked_hosts.drain().collect()
    };
    let mut handles = Vec::new();
    for h in hosts_to_close {
        handles.push(tokio::spawn(async move {
            close_control_master(&h).await;
        }));
    }
    for handle in handles {
        let _ = handle.await;
    }
    let _ = fs::remove_file(&sock);
    Ok(())
}

async fn handle_client(
    stream: UnixStream,
    state: Arc<RwLock<DaemonState>>,
    poll_done: Arc<Notify>,
    shutdown_notify: Arc<Notify>,
) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    let Some(line) = lines.next_line().await? else {
        return Ok(());
    };

    let req: IpcRequest = match serde_json::from_str(&line) {
        Ok(r) => r,
        Err(e) => {
            let resp = IpcResponse::Error {
                message: format!("invalid IPC request: {}", e),
            };
            write_response(&mut writer, &resp).await?;
            return Ok(());
        }
    };

    let resp = match req {
        IpcRequest::Status => {
            let cfg = AppConfig::load().unwrap_or_default();
            let st = state.read().await;
            IpcResponse::Status {
                daemon: build_meta(&st, &cfg),
            }
        }
        IpcRequest::Shutdown => {
            {
                let mut st = state.write().await;
                st.shutting_down = true;
            }
            let resp = IpcResponse::Ack {
                message: "Daemon shutting down".to_string(),
            };
            write_response(&mut writer, &resp).await?;
            shutdown_notify.notify_one();
            return Ok(());
        }
        IpcRequest::GetSnapshot {
            force_refresh,
            wait_ms,
        } => {
            let cfg = AppConfig::load().unwrap_or_default();
            let selected = cfg.selected_hosts.clone();
            let selected_set: HashSet<String> = selected.iter().cloned().collect();

            // Prune deselected hosts & close their control sockets
            let removed_hosts: Vec<String> = {
                let mut st = state.write().await;
                st.last_activity = Instant::now();
                let removed: Vec<String> = st
                    .tracked_hosts
                    .iter()
                    .filter(|h| !selected_set.contains(*h))
                    .cloned()
                    .collect();
                for h in &removed {
                    st.tracked_hosts.remove(h);
                    st.snapshots.remove(h);
                }
                for h in &selected {
                    st.tracked_hosts.insert(h.clone());
                }
                removed
            };
            for h in removed_hosts {
                tokio::spawn(async move {
                    close_control_master(&h).await;
                });
            }

            if !selected.is_empty() {
                let (needs_poll, has_missing_host) = {
                    let st = state.read().await;
                    let missing = selected.iter().any(|h| !st.snapshots.contains_key(h));
                    let stale = st
                        .last_poll_completed
                        .map(|t| t.elapsed() >= Duration::from_millis(1500))
                        .unwrap_or(true);
                    (force_refresh || missing || stale, missing)
                };

                if needs_poll {
                    trigger_poll(
                        Arc::clone(&state),
                        Arc::clone(&poll_done),
                        selected.clone(),
                        cfg.connect_timeout_secs,
                    )
                    .await;
                }

                // Wait briefly only on cold start / missing hosts / explicit force_refresh.
                // Warm cache hits return immediately (<5ms) while background refresh runs!
                if (force_refresh || has_missing_host) && wait_ms > 0 {
                    let deadline = Duration::from_millis(wait_ms);
                    let wait_fut = async {
                        loop {
                            let notified = poll_done.notified();
                            let still_in_flight = state.read().await.in_flight;
                            if !still_in_flight {
                                break;
                            }
                            notified.await;
                        }
                    };
                    let _ = tokio::time::timeout(deadline, wait_fut).await;
                }
            }

            let st = state.read().await;
            let now_epoch = Utc::now().timestamp();
            let hosts: Vec<HostGpuSnapshot> = selected
                .iter()
                .map(|h| {
                    st.snapshots
                        .get(h)
                        .cloned()
                        .unwrap_or_else(|| HostGpuSnapshot {
                            host: h.clone(),
                            status: HostStatus::Connecting,
                            gpus: Vec::new(),
                            sys: None,
                            latency_ms: 0,
                            fetched_at_epoch: now_epoch,
                            error: None,
                        })
                })
                .collect();

            IpcResponse::Snapshot {
                hosts,
                daemon: build_meta(&st, &cfg),
            }
        }
    };

    write_response(&mut writer, &resp).await
}

fn build_meta(st: &DaemonState, cfg: &AppConfig) -> DaemonMeta {
    DaemonMeta {
        pid: std::process::id(),
        uptime_secs: st.started_at.elapsed().as_secs(),
        idle_ttl_secs: cfg.idle_ttl_secs,
        poll_in_flight: st.in_flight,
        warm_hosts: st
            .snapshots
            .values()
            .filter(|s| s.status == HostStatus::Ok)
            .count(),
    }
}

async fn trigger_poll(
    state: Arc<RwLock<DaemonState>>,
    poll_done: Arc<Notify>,
    hosts: Vec<String>,
    connect_timeout_secs: u64,
) {
    {
        let mut st = state.write().await;
        if st.in_flight || st.shutting_down {
            return;
        }
        st.in_flight = true;
    }

    tokio::spawn(async move {
        let mut handles = Vec::with_capacity(hosts.len());
        for host in hosts {
            handles.push(tokio::spawn(async move {
                poll_host(&host, connect_timeout_secs).await
            }));
        }

        let mut results = Vec::with_capacity(handles.len());
        for h in handles {
            if let Ok(snap) = h.await {
                results.push(snap);
            }
        }

        {
            let mut st = state.write().await;
            if !st.shutting_down {
                for mut snap in results {
                    if st.tracked_hosts.contains(&snap.host) {
                        if let Some(prev) = st.snapshots.get(&snap.host)
                            && let (Some(prev_sys), Some(cur_sys)) = (&prev.sys, &mut snap.sys)
                        {
                            cur_sys.apply_cpu_delta(prev_sys);
                        }
                        st.snapshots.insert(snap.host.clone(), snap);
                    }
                }
                st.last_poll_completed = Some(Instant::now());
            }
            st.in_flight = false;
        }
        poll_done.notify_waiters();
    });
}

async fn write_response<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    resp: &IpcResponse,
) -> Result<()> {
    let mut bytes = serde_json::to_vec(resp)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

/// Client helper: connects to daemon socket, auto-spawning `srvmon daemon` on-demand if not running.
pub async fn send_request(req: &IpcRequest, auto_spawn: bool) -> Result<IpcResponse> {
    let sock = socket_path()?;
    let stream = match UnixStream::connect(&sock).await {
        Ok(s) => s,
        Err(_) if auto_spawn => {
            spawn_daemon_detached()?;
            let mut connected = None;
            for _ in 0..60 {
                tokio::time::sleep(Duration::from_millis(25)).await;
                if let Ok(s) = UnixStream::connect(&sock).await {
                    connected = Some(s);
                    break;
                }
            }
            connected.context("timed out waiting for srvmon daemon to start")?
        }
        Err(e) => {
            bail!("srvmon daemon is not running ({})", e);
        }
    };

    let (reader, mut writer) = stream.into_split();
    let mut payload = serde_json::to_vec(req)?;
    payload.push(b'\n');
    writer.write_all(&payload).await?;
    writer.flush().await?;

    let mut lines = BufReader::new(reader).lines();
    let Some(line) = lines.next_line().await? else {
        bail!("daemon closed connection without response");
    };
    let resp: IpcResponse = serde_json::from_str(&line)?;
    Ok(resp)
}

fn spawn_daemon_detached() -> Result<()> {
    let exe = std::env::current_exe().context("failed to determine current executable path")?;
    let mut cmd = StdCommand::new(exe);
    cmd.arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Detach into its own session so Alfred finishing a script never SIGHUPs/kills the daemon
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().context("failed to spawn srvmon daemon")?;
    Ok(())
}
