#![recursion_limit = "256"]

mod alfred_ui;
mod config;
mod daemon;
mod ipc;
mod nvidia;
mod poller;
mod ssh_config;
mod ssh_ui;

use crate::config::{AppConfig, LayoutMode};
use crate::daemon::{run_daemon, send_request};
use crate::ipc::{IpcRequest, IpcResponse};
use crate::nvidia::HostStatus;
use crate::ssh_config::{audit_ssh_security, discover_ssh_hosts, validate_host_alias};
use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use std::path::Path;
use std::process::Command;

#[derive(Parser)]
#[command(
    name = "srvmon",
    version,
    about = "Fast Rust multi-server GPU, System & SSH monitor for Alfred 6"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the on-demand local Unix-socket daemon (auto-spawned on first query)
    Daemon,

    /// Stop the running daemon and close all warm SSH ControlMaster sockets
    Stop,

    /// Show daemon status
    Status,

    /// Print GPU status of selected servers in terminal
    Ls {
        /// Force fresh SSH poll instead of returning cached warm snapshot
        #[arg(short, long)]
        refresh: bool,
        /// Output raw JSON
        #[arg(long)]
        json: bool,
    },

    /// List all hosts discovered from ~/.ssh/config and selection state
    Hosts,

    /// Select SSH hosts for GPU monitoring (order = priority)
    Select { hosts: Vec<String> },

    /// Set or inspect layout mode (`optimal` or `priority`)
    Layout { mode: Option<String> },

    /// Run SSH config & runtime permission security audit
    Audit,

    /// Open an SSH terminal session to a validated host alias (or user@host)
    OpenSsh {
        host: String,
        /// Open in a new iTerm2 window instead of a new tab
        #[arg(long)]
        window: bool,
    },

    /// SSH Launcher UI: load visible hosts (+ warm GPU badges if daemon already running)
    SshUiLoad {
        #[arg(default_value = "")]
        selected_host: String,
    },

    /// SSH Launcher UI: hide an unused host from the main SSH list
    SshUiHide {
        #[arg(default_value = "")]
        host: String,
    },

    /// SSH Launcher UI: copy `ssh <host>` to clipboard
    SshUiCopy {
        #[arg(default_value = "")]
        host: String,
    },

    /// SSH Launcher UI: open Show/Hide & Pin management sheet
    SshUiManageOpen,

    /// SSH Launcher UI: toggle Show/Hide for a host
    SshUiManageToggle {
        #[arg(default_value = "")]
        host: String,
    },

    /// SSH Launcher UI: toggle Pin for a host
    SshUiManagePin {
        #[arg(default_value = "")]
        host: String,
    },

    /// SSH Launcher UI: return to Manage list from Edit view
    SshUiManageBack {
        #[arg(default_value = "")]
        host: String,
    },

    /// SSH Launcher UI: open inline Edit form for a host inside Manage sheet
    SshUiEditOpen {
        #[arg(default_value = "")]
        host: String,
    },

    /// SSH Launcher UI: validate and save edited SSH host (alias, hostname, user, port, identity, proxyjump)
    SshUiEditSave {
        original_alias: String,
        new_alias: String,
        hostname: String,
        user: String,
        port: String,
        identity_file: String,
        proxy_jump: String,
    },

    /// SSH Launcher UI: open + Add SSH Server form sheet
    SshUiAddOpen,

    /// SSH Launcher UI: save new SSH host and refresh SSH list
    SshUiAddSave {
        alias: String,
        hostname: String,
        user: String,
        port: String,
        identity_file: String,
        proxy_jump: String,
        trust_key: String,
        monitor_gpu: String,
    },

    /// Unified Alfred 6 UI pulse handler (supports both GPU and SSH tabs)
    UiPulse {
        #[arg(default_value = "gpu")]
        active_tab: String,
        #[arg(default_value = "")]
        selected_host: String,
        #[arg(default_value = "")]
        query: String,
        #[arg(default_value = "search")]
        focus_zone: String,
        #[arg(default_value = "0")]
        detail_height: String,
        #[arg(default_value = "590")]
        rack_height: String,
        #[arg(default_value = "")]
        ssh_selected_host: String,
        #[arg(default_value = "0")]
        initialized: String,
    },

    /// Unified Alfred 6 UI in-place tab switch (`gpu` or `ssh`)
    UiTab {
        target_tab: String,
        #[arg(default_value = "")]
        selected_host: String,
        #[arg(default_value = "")]
        query: String,
        #[arg(default_value = "0")]
        detail_height: String,
        #[arg(default_value = "590")]
        rack_height: String,
        #[arg(default_value = "")]
        ssh_selected_host: String,
    },

    /// Alfred 6 UI manual refresh button handler (works for active tab)
    UiRefresh {
        #[arg(default_value = "gpu")]
        active_tab: String,
        #[arg(default_value = "")]
        selected_host: String,
        #[arg(default_value = "")]
        query: String,
        #[arg(default_value = "search")]
        focus_zone: String,
        #[arg(default_value = "0")]
        detail_height: String,
        #[arg(default_value = "590")]
        rack_height: String,
        #[arg(default_value = "")]
        ssh_selected_host: String,
    },

    /// Alfred 6 UI search filter handler
    UiFilter {
        #[arg(default_value = "")]
        query: String,
        #[arg(default_value = "0")]
        detail_height: String,
        #[arg(default_value = "590")]
        rack_height: String,
        #[arg(default_value = "gpu")]
        active_tab: String,
    },

    /// Alfred 6 UI 2D arrow-key card navigation (up/down/left/right)
    UiNav {
        dir: String,
        #[arg(default_value = "")]
        current_host: String,
        #[arg(default_value = "")]
        query: String,
        #[arg(default_value = "search")]
        focus_zone: String,
        #[arg(default_value = "0")]
        detail_height: String,
        #[arg(default_value = "590")]
        rack_height: String,
        #[arg(default_value = "gpu")]
        active_tab: String,
    },

    /// Alfred 6 UI direct card click selection
    UiSelect {
        target_host: String,
        #[arg(default_value = "")]
        query: String,
        #[arg(default_value = "0")]
        detail_height: String,
        #[arg(default_value = "590")]
        rack_height: String,
        #[arg(default_value = "gpu")]
        active_tab: String,
    },

    /// Alfred 6 UI return focus to GPU search box
    UiFocusSearch {
        #[arg(default_value = "")]
        query: String,
        #[arg(default_value = "0")]
        detail_height: String,
        #[arg(default_value = "590")]
        rack_height: String,
        #[arg(default_value = "gpu")]
        active_tab: String,
    },

    /// Alfred 6 UI Enter pressed inside GPU search box
    UiSearchEnter {
        #[arg(default_value = "")]
        query: String,
        #[arg(default_value = "0")]
        detail_height: String,
        #[arg(default_value = "590")]
        rack_height: String,
        #[arg(default_value = "gpu")]
        active_tab: String,
    },

    /// Alfred 6 UI: open the Servers (GPU) or Manage (SSH) sheet for active tab
    UiManageOpen {
        #[arg(default_value = "gpu")]
        active_tab: String,
    },

    /// Alfred 6 UI: open the + Add SSH Server form sheet for active tab
    UiAddOpen {
        #[arg(default_value = "gpu")]
        active_tab: String,
    },

    /// Alfred 6 UI: open the server selection & priority sheet
    UiServersOpen,

    /// Alfred 6 UI: toggle a server in the monitored list
    UiServerToggle {
        #[arg(default_value = "")]
        host: String,
    },

    /// Alfred 6 UI: move a monitored server up/down in priority order
    UiServerMove {
        #[arg(default_value = "")]
        host: String,
        #[arg(default_value = "up")]
        dir: String,
    },

    /// Alfred 6 UI: toggle Optimal vs Priority rack layout mode
    UiLayoutToggle,

    /// Alfred 6 UI: check SHA256 host key fingerprint before saving
    UiAddCheck {
        #[arg(default_value = "")]
        hostname: String,
        #[arg(default_value = "22")]
        port: String,
        #[arg(default_value = "")]
        proxy_jump: String,
    },

    /// Alfred 6 UI: validate and save new SSH server to ~/.ssh/config.d/srvmon.conf
    UiAddSave {
        alias: String,
        hostname: String,
        user: String,
        port: String,
        identity_file: String,
        proxy_jump: String,
        trust_key: String,
        monitor_now: String,
    },
}

fn parse_bool_flag(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
}

fn parse_u32_or(s: &str, default: u32) -> u32 {
    s.trim().parse::<u32>().unwrap_or(default)
}

fn validate_ssh_target(target: &str) -> Result<()> {
    let trimmed = target.trim();
    if let Some((user, host)) = trimmed.split_once('@') {
        ssh_config::validate_username(user)?;
        ssh_config::validate_hostname(host)?;
        Ok(())
    } else {
        validate_host_alias(trimmed)
    }
}

fn open_ssh_terminal(host: &str, new_window: bool) -> Result<()> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    validate_ssh_target(trimmed)?;

    // Record in recent SSH history if it's a config alias (not ad-hoc user@host)
    if !trimmed.contains('@')
        && let Ok(mut cfg) = AppConfig::load()
    {
        cfg.record_ssh_recent(trimmed);
        let _ = cfg.save();
    }

    let ssh_cmd = format!("ssh -- {}", trimmed);
    if Path::new("/Applications/iTerm.app").exists() {
        let script = if new_window {
            format!(
                concat!(
                    "tell application \"iTerm\"\n",
                    "  activate\n",
                    "  create window with default profile command \"{}\"\n",
                    "end tell"
                ),
                ssh_cmd
            )
        } else {
            format!(
                concat!(
                    "tell application \"iTerm\"\n",
                    "  activate\n",
                    "  if (count of windows) = 0 then\n",
                    "    create window with default profile command \"{}\"\n",
                    "  else\n",
                    "    tell current window to create tab with default profile command \"{}\"\n",
                    "  end if\n",
                    "end tell"
                ),
                ssh_cmd, ssh_cmd
            )
        };
        Command::new("/usr/bin/osascript")
            .args(["-e", &script])
            .status()?;
    } else {
        let script = format!(
            concat!(
                "tell application \"Terminal\"\n",
                "  activate\n",
                "  do script \"{}\"\n",
                "end tell"
            ),
            ssh_cmd
        );
        Command::new("/usr/bin/osascript")
            .args(["-e", &script])
            .status()?;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Daemon => {
            run_daemon().await?;
        }
        Commands::Stop => match send_request(&IpcRequest::Shutdown, false).await {
            Ok(IpcResponse::Ack { message }) => println!("{}", message),
            Ok(other) => println!("{:?}", other),
            Err(_) => println!("Daemon is not running."),
        },
        Commands::Status => match send_request(&IpcRequest::Status, false).await {
            Ok(IpcResponse::Status { daemon }) => {
                println!(
                    "running pid={} uptime={}s idle_ttl={}s warm_hosts={} in_flight={}",
                    daemon.pid,
                    daemon.uptime_secs,
                    daemon.idle_ttl_secs,
                    daemon.warm_hosts,
                    daemon.poll_in_flight
                );
            }
            Ok(other) => println!("{:?}", other),
            Err(_) => println!("stopped"),
        },
        Commands::Ls { refresh, json } => {
            let cfg = AppConfig::load()?;
            if cfg.selected_hosts.is_empty() {
                println!(
                    "No servers selected. Run `srvmon hosts` or open Alfred (`gpu`) -> Servers (⌘E)."
                );
                return Ok(());
            }
            let resp = send_request(
                &IpcRequest::GetSnapshot {
                    force_refresh: refresh,
                    wait_ms: 8000,
                },
                true,
            )
            .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
                return Ok(());
            }
            match resp {
                IpcResponse::Snapshot { hosts, daemon } => {
                    for h in &hosts {
                        if h.status == HostStatus::Ok {
                            let sys_str = h
                                .sys
                                .as_ref()
                                .map(|s| {
                                    format!(
                                        " | CPU {:.0}% ({}c) RAM {:.1}/{:.0}G Disk {}%",
                                        s.cpu_pct,
                                        s.cpu_cores,
                                        s.mem_used_mib as f64 / 1024.0,
                                        s.mem_total_mib as f64 / 1024.0,
                                        s.disk_pct
                                    )
                                })
                                .unwrap_or_default();
                            println!(
                                "=== {} ({}/{} free, {}ms{}) ===",
                                h.host,
                                h.free_gpu_count(),
                                h.gpus.len(),
                                h.latency_ms,
                                sys_str
                            );
                            for g in &h.gpus {
                                println!(
                                    "  #{} {:<22} {:>5.1}/{:<5.1} GiB  {:>3}%  {:>2}°C  {}",
                                    g.index,
                                    g.short_name,
                                    g.memory_used_mib as f64 / 1024.0,
                                    g.memory_total_mib as f64 / 1024.0,
                                    g.utilization_gpu.unwrap_or(0),
                                    g.temperature_c.unwrap_or(0),
                                    g.occupiers_summary()
                                );
                            }
                        } else {
                            println!(
                                "=== {} ({:?}, {}ms): {} ===",
                                h.host,
                                h.status,
                                h.latency_ms,
                                h.error.as_deref().unwrap_or("")
                            );
                        }
                    }
                    println!(
                        "daemon: pid={} uptime={}s warm_hosts={} layout={}",
                        daemon.pid,
                        daemon.uptime_secs,
                        daemon.warm_hosts,
                        cfg.layout_mode.label()
                    );
                }
                IpcResponse::Error { message } => bail!("{}", message),
                _ => {}
            }
        }
        Commands::Hosts => {
            let cfg = AppConfig::load()?;
            let hosts = discover_ssh_hosts()?;
            for h in hosts {
                let mark = match cfg.priority_index(&h.alias) {
                    Some(i) => format!("#{}", i + 1),
                    None => "  ".to_string(),
                };
                println!(
                    "[{}] {:<16} {:<24} ({})",
                    mark,
                    h.alias,
                    h.hostname.as_deref().unwrap_or("-"),
                    h.source_label
                );
            }
        }
        Commands::Select { hosts } => {
            for h in &hosts {
                validate_host_alias(h)?;
            }
            let mut cfg = AppConfig::load()?;
            cfg.selected_hosts = hosts;
            cfg.dedup_hosts();
            cfg.save()?;
            println!("Selected hosts (priority order): {:?}", cfg.selected_hosts);
        }
        Commands::Layout { mode } => {
            let mut cfg = AppConfig::load()?;
            if let Some(m) = mode {
                cfg.layout_mode = match m.trim().to_ascii_lowercase().as_str() {
                    "optimal" | "opt" => LayoutMode::Optimal,
                    "priority" | "prio" => LayoutMode::Priority,
                    other => bail!(
                        "Unknown layout mode '{}' (expected 'optimal' or 'priority')",
                        other
                    ),
                };
                cfg.save()?;
            }
            println!("layout_mode: {}", cfg.layout_mode.label());
        }
        Commands::Audit => {
            let a = audit_ssh_security()?;
            println!("{}", serde_json::to_string_pretty(&a)?);
        }
        Commands::OpenSsh { host, window } => {
            open_ssh_terminal(&host, window)?;
        }
        Commands::SshUiLoad { selected_host } => {
            let val = ssh_ui::cmd_ssh_ui_load(&selected_host).await?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::SshUiHide { host } => {
            let val = ssh_ui::cmd_ssh_ui_hide(&host).await?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::SshUiCopy { host } => {
            let val = ssh_ui::cmd_ssh_ui_copy(&host)?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::SshUiManageOpen => {
            let val = ssh_ui::cmd_ssh_ui_manage_open()?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::SshUiManageToggle { host } => {
            let val = ssh_ui::cmd_ssh_ui_manage_toggle(&host).await?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::SshUiManagePin { host } => {
            let val = ssh_ui::cmd_ssh_ui_manage_pin(&host).await?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::SshUiManageBack { host } => {
            let val = ssh_ui::cmd_ssh_ui_manage_back(&host)?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::SshUiEditOpen { host } => {
            let val = ssh_ui::cmd_ssh_ui_edit_open(&host)?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::SshUiEditSave {
            original_alias,
            new_alias,
            hostname,
            user,
            port,
            identity_file,
            proxy_jump,
        } => {
            let val = ssh_ui::cmd_ssh_ui_edit_save(
                &original_alias,
                &new_alias,
                &hostname,
                &user,
                &port,
                &identity_file,
                &proxy_jump,
            )
            .await;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::SshUiAddOpen => {
            let val = ssh_ui::cmd_ssh_ui_add_open();
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::SshUiAddSave {
            alias,
            hostname,
            user,
            port,
            identity_file,
            proxy_jump,
            trust_key,
            monitor_gpu,
        } => {
            let val = ssh_ui::cmd_ssh_ui_add_save(
                &alias,
                &hostname,
                &user,
                &port,
                &identity_file,
                &proxy_jump,
                parse_bool_flag(&trust_key),
                parse_bool_flag(&monitor_gpu),
            )
            .await;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiPulse {
            active_tab,
            selected_host,
            query,
            focus_zone,
            detail_height,
            rack_height,
            ssh_selected_host,
            initialized,
        } => {
            let first_init = initialized.trim() != "1";
            let tab = active_tab.trim().to_ascii_lowercase();
            let dh = parse_u32_or(&detail_height, 0);
            let rh = parse_u32_or(&rack_height, 590);
            let val = if tab == "ssh" {
                if first_init {
                    ssh_ui::cmd_ssh_ui_activate(&ssh_selected_host, true).await?
                } else {
                    serde_json::json!({ "pulse": { "interval": 0 } })
                }
            } else {
                let view = alfred_ui::MonitorView::parse(&tab);
                alfred_ui::cmd_ui_poll(
                    view,
                    false,
                    &selected_host,
                    &query,
                    &focus_zone,
                    dh,
                    rh,
                    first_init,
                    false,
                )
                .await?
            };
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiTab {
            target_tab,
            selected_host,
            query,
            detail_height,
            rack_height,
            ssh_selected_host,
        } => {
            let tab = target_tab.trim().to_ascii_lowercase();
            let dh = parse_u32_or(&detail_height, 0);
            let rh = parse_u32_or(&rack_height, 590);
            let val = if tab == "ssh" {
                ssh_ui::cmd_ssh_ui_activate(&ssh_selected_host, true).await?
            } else {
                let view = alfred_ui::MonitorView::parse(&tab);
                alfred_ui::cmd_ui_poll(
                    view,
                    false,
                    &selected_host,
                    &query,
                    "search",
                    dh,
                    rh,
                    true,
                    true,
                )
                .await?
            };
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiRefresh {
            active_tab,
            selected_host,
            query,
            focus_zone,
            detail_height,
            rack_height,
            ssh_selected_host,
        } => {
            let tab = active_tab.trim().to_ascii_lowercase();
            let dh = parse_u32_or(&detail_height, 0);
            let rh = parse_u32_or(&rack_height, 590);
            let val = if tab == "ssh" {
                ssh_ui::cmd_ssh_ui_load(&ssh_selected_host).await?
            } else {
                let view = alfred_ui::MonitorView::parse(&tab);
                alfred_ui::cmd_ui_poll(
                    view,
                    true,
                    &selected_host,
                    &query,
                    &focus_zone,
                    dh,
                    rh,
                    false,
                    false,
                )
                .await?
            };
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiFilter {
            query,
            detail_height,
            rack_height,
            active_tab,
        } => {
            let view = alfred_ui::MonitorView::parse(&active_tab);
            let val = alfred_ui::cmd_ui_filter(
                view,
                &query,
                parse_u32_or(&detail_height, 0),
                parse_u32_or(&rack_height, 590),
            )
            .await?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiNav {
            dir,
            current_host,
            query,
            focus_zone,
            detail_height,
            rack_height,
            active_tab,
        } => {
            let view = alfred_ui::MonitorView::parse(&active_tab);
            let val = alfred_ui::cmd_ui_nav(
                view,
                &dir,
                &current_host,
                &query,
                &focus_zone,
                parse_u32_or(&detail_height, 0),
                parse_u32_or(&rack_height, 590),
            )
            .await?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiSelect {
            target_host,
            query,
            detail_height,
            rack_height,
            active_tab,
        } => {
            let view = alfred_ui::MonitorView::parse(&active_tab);
            let val = alfred_ui::cmd_ui_select(
                view,
                &target_host,
                &query,
                parse_u32_or(&detail_height, 0),
                parse_u32_or(&rack_height, 590),
            )
            .await?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiFocusSearch {
            query,
            detail_height,
            rack_height,
            active_tab,
        } => {
            let view = alfred_ui::MonitorView::parse(&active_tab);
            let val = alfred_ui::cmd_ui_focus_search(
                view,
                &query,
                parse_u32_or(&detail_height, 0),
                parse_u32_or(&rack_height, 590),
            )
            .await?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiSearchEnter {
            query,
            detail_height,
            rack_height,
            active_tab,
        } => {
            let view = alfred_ui::MonitorView::parse(&active_tab);
            let val = alfred_ui::cmd_ui_search_enter(
                view,
                &query,
                parse_u32_or(&detail_height, 0),
                parse_u32_or(&rack_height, 590),
            )
            .await?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiManageOpen { active_tab } => {
            let val = if active_tab.trim().eq_ignore_ascii_case("ssh") {
                ssh_ui::cmd_ssh_ui_manage_open()?
            } else {
                alfred_ui::cmd_ui_servers_open()?
            };
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiAddOpen { active_tab } => {
            let val = if active_tab.trim().eq_ignore_ascii_case("ssh") {
                ssh_ui::cmd_ssh_ui_add_open()
            } else {
                alfred_ui::cmd_ui_add_open()
            };
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiServersOpen => {
            let val = alfred_ui::cmd_ui_servers_open()?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiServerToggle { host } => {
            let val = alfred_ui::cmd_ui_server_toggle(&host).await?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiServerMove { host, dir } => {
            let val = alfred_ui::cmd_ui_server_move(&host, &dir)?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiLayoutToggle => {
            let val = alfred_ui::cmd_ui_layout_toggle()?;
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiAddCheck {
            hostname,
            port,
            proxy_jump,
        } => {
            let val = alfred_ui::cmd_ui_add_check(&hostname, &port, &proxy_jump);
            println!("{}", serde_json::to_string(&val)?);
        }
        Commands::UiAddSave {
            alias,
            hostname,
            user,
            port,
            identity_file,
            proxy_jump,
            trust_key,
            monitor_now,
        } => {
            let val = alfred_ui::cmd_ui_add_save(
                &alias,
                &hostname,
                &user,
                &port,
                &identity_file,
                &proxy_jump,
                parse_bool_flag(&trust_key),
                parse_bool_flag(&monitor_now),
            )
            .await;
            println!("{}", serde_json::to_string(&val)?);
        }
    }

    Ok(())
}
