use crate::alfred_ui::cmd_ui_add_check;
use crate::config::{AppConfig, record_ui_tab_state};
use crate::daemon::send_request;
use crate::ipc::{IpcRequest, IpcResponse};
use crate::nvidia::{HostGpuSnapshot, HostStatus};
use crate::ssh_config::{
    AddSshHostRequest, EditSshHostRequest, SshHostEntry, add_ssh_host, audit_ssh_security,
    discover_ssh_hosts, edit_ssh_host, validate_host_alias, validate_identity_file, validate_port,
    validate_proxy_jump,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", taken)
    } else {
        taken
    }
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

fn endpoint_string(h: &SshHostEntry) -> String {
    match (&h.user, &h.hostname, h.port) {
        (Some(u), Some(hn), Some(p)) if p != 22 => format!("{}@{}:{}", u, hn, p),
        (Some(u), Some(hn), _) => format!("{}@{}", u, hn),
        (None, Some(hn), Some(p)) if p != 22 => format!("{}:{}", hn, p),
        (None, Some(hn), _) => hn.clone(),
        _ => h.source_label.clone(),
    }
}

/// Non-blocking peek at warm srvmon daemon cache. Never auto-spawns or blocks SSH launcher.
async fn peek_warm_gpu_map() -> (HashMap<String, HostGpuSnapshot>, bool) {
    let Ok(resp) = send_request(
        &IpcRequest::GetSnapshot {
            force_refresh: false,
            wait_ms: 0,
        },
        false,
    )
    .await
    else {
        return (HashMap::new(), false);
    };

    if let IpcResponse::Snapshot { hosts, .. } = resp {
        let map = hosts.into_iter().map(|h| (h.host.clone(), h)).collect();
        (map, true)
    } else {
        (HashMap::new(), false)
    }
}

fn sort_visible_hosts(all_hosts: &[SshHostEntry], cfg: &AppConfig) -> Vec<SshHostEntry> {
    let mut visible: Vec<(usize, SshHostEntry)> = all_hosts
        .iter()
        .enumerate()
        .filter(|(_, h)| !h.is_git_host && !cfg.is_ssh_hidden(&h.alias))
        .map(|(i, h)| (i, h.clone()))
        .collect();

    visible.sort_by_key(|(orig_idx, h)| {
        let pin_rank = cfg
            .ssh_pinned_hosts
            .iter()
            .position(|x| x == &h.alias)
            .map(|p| (0usize, p))
            .unwrap_or((1, 0));
        let recent_rank = cfg
            .ssh_recent_hosts
            .iter()
            .position(|x| x == &h.alias)
            .map(|p| (0usize, p))
            .unwrap_or((1, 0));
        let gpu_rank = cfg
            .priority_index(&h.alias)
            .map(|p| (0usize, p))
            .unwrap_or((1, 0));
        (pin_rank, recent_rank, gpu_rank, *orig_idx)
    });

    visible.into_iter().map(|(_, h)| h).collect()
}

fn build_ssh_rows(
    visible: &[SshHostEntry],
    cfg: &AppConfig,
    gpu_map: &HashMap<String, HostGpuSnapshot>,
) -> Vec<Value> {
    let mut rows = Vec::with_capacity(visible.len());

    for h in visible {
        let pinned = cfg.is_ssh_pinned(&h.alias);
        let endpoint = endpoint_string(h);
        let snap = gpu_map.get(&h.alias);

        let mut sub_parts = vec![endpoint.clone()];
        if let Some(ref pj) = h.proxy_jump {
            sub_parts.push(format!("via {}", pj));
        }

        let (dot_col, right_top, right_top_col, right_sub, gpu_match) = match snap {
            Some(s) if s.status == HostStatus::Ok && !s.gpus.is_empty() => {
                let free = s.free_gpu_count();
                let total = s.gpus.len();
                let used: u64 = s.gpus.iter().map(|g| g.memory_used_mib).sum();
                let cap: u64 = s.gpus.iter().map(|g| g.memory_total_mib).sum();
                let model = s.gpus[0].short_name.clone();
                sub_parts.push(format!("{} ×{}", model, total));
                if let Some(ref sys) = s.sys {
                    sub_parts.push(format!(
                        "CPU {:.0}% · RAM {}/{} · Disk {}%",
                        sys.cpu_pct,
                        fmt_gib_compact(sys.mem_used_mib),
                        fmt_gib_compact(sys.mem_total_mib),
                        sys.disk_pct
                    ));
                }

                let col = if free > 0 {
                    "systemGreenColor"
                } else {
                    "systemRedColor"
                };
                (
                    col,
                    format!("{}/{} FREE", free, total),
                    col,
                    format!("{}/{}", fmt_gib_compact(used), fmt_gib_compact(cap)),
                    format!(
                        "{} {} cpu ram",
                        model,
                        if free > 0 {
                            "free gpu"
                        } else {
                            "busy full gpu"
                        }
                    ),
                )
            }
            Some(s) if s.status == HostStatus::Ok && s.sys.is_some() => {
                let sys = s.sys.as_ref().unwrap();
                sub_parts.push(format!(
                    "{}c · Disk {}% · up {}",
                    sys.cpu_cores,
                    sys.disk_pct,
                    sys.uptime_compact()
                ));
                let worst = (sys.cpu_pct as f64 / 100.0)
                    .max(sys.mem_ratio())
                    .max(sys.disk_ratio());
                let col = if worst >= 0.90 {
                    "systemRedColor"
                } else if worst >= 0.75 {
                    "systemOrangeColor"
                } else if worst >= 0.50 {
                    "systemYellowColor"
                } else {
                    "systemGreenColor"
                };
                (
                    col,
                    format!("CPU {:.0}%", sys.cpu_pct),
                    col,
                    format!(
                        "RAM {}/{}",
                        fmt_gib_compact(sys.mem_used_mib),
                        fmt_gib_compact(sys.mem_total_mib)
                    ),
                    "cpu ram disk sys".to_string(),
                )
            }
            Some(s) if s.status == HostStatus::Offline => (
                "systemGrayColor",
                "OFFLINE".to_string(),
                "secondaryLabelColor",
                h.source_label.clone(),
                "offline".to_string(),
            ),
            _ => {
                if let Some(ref note) = h.note {
                    sub_parts.push(truncate_chars(note, 38));
                }
                let is_gpu_mon = cfg.is_selected(&h.alias);
                let dot = if pinned {
                    "systemYellowColor"
                } else if is_gpu_mon {
                    "systemTealColor"
                } else {
                    "systemBlueColor"
                };
                let badge = if is_gpu_mon {
                    "GPU"
                } else if h.source_label.contains("srvmon.conf") {
                    "custom"
                } else {
                    "SSH"
                };
                let port_str = h
                    .port
                    .map(|p| format!("port {}", p))
                    .unwrap_or_else(|| "port 22".to_string());
                (
                    dot,
                    badge.to_string(),
                    "secondaryLabelColor",
                    port_str,
                    if is_gpu_mon { "gpu" } else { "ssh" }.to_string(),
                )
            }
        };

        let title = if pinned {
            format!("★ {}", h.alias)
        } else {
            h.alias.clone()
        };

        let sub_line = sub_parts.join("  ·  ");
        let footer_preview = format!(
            "ssh {}   ·   {}{}",
            h.alias,
            endpoint,
            h.proxy_jump
                .as_deref()
                .map(|p| format!("   ·   ProxyJump {}", p))
                .unwrap_or_default()
        );
        let match_str = format!(
            "{} {} {} {} {}",
            h.alias,
            endpoint,
            h.note.as_deref().unwrap_or(""),
            h.proxy_jump.as_deref().unwrap_or(""),
            gpu_match
        );

        rows.push(json!({
            "uid": h.alias,
            "host": h.alias,
            "match": match_str,
            "footer_info": footer_preview,
            "dot.contenttintcolour": dot_col,
            "aliasLbl.text": title,
            "subLbl.text": sub_line,
            "badgeTop.text": right_top,
            "badgeTop.colour": right_top_col,
            "badgeSub.text": right_sub
        }));
    }

    rows
}

fn build_ssh_main_update(
    all_hosts: &[SshHostEntry],
    cfg: &AppConfig,
    gpu_map: &HashMap<String, HostGpuSnapshot>,
    daemon_warm: bool,
    keep_select: &str,
) -> Value {
    let visible = sort_visible_hosts(all_hosts, cfg);
    let rows = build_ssh_rows(&visible, cfg, gpu_map);
    let non_git_total = all_hosts.iter().filter(|h| !h.is_git_host).count();
    let hidden_count = non_git_total.saturating_sub(visible.len());

    let summary = if hidden_count > 0 {
        format!(
            "{} visible · {} hidden{}",
            visible.len(),
            hidden_count,
            if daemon_warm {
                " · live GPU/CPU/RAM"
            } else {
                ""
            }
        )
    } else {
        format!(
            "{} servers from ~/.ssh/config{}",
            visible.len(),
            if daemon_warm {
                " · live GPU/CPU/RAM"
            } else {
                ""
            }
        )
    };

    let active = if !keep_select.is_empty() {
        rows.iter()
            .find(|r| r.get("host").and_then(Value::as_str) == Some(keep_select))
            .or_else(|| rows.first())
    } else {
        rows.first()
    };

    let (active_host, footer_info) = if let Some(r) = active {
        (
            r.get("host")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            r.get("footer_info")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        )
    } else {
        (
            String::new(),
            "All hosts hidden — click Manage (⌘E) to restore or + SSH (⌘N) to add".to_string(),
        )
    };

    let mut list_update = json!({ "data": { "src": rows } });
    if !active_host.is_empty() {
        list_update["data"]["select"] = json!(active_host);
    }

    json!({
        "variables": {
            "ssh_selected_host": active_host
        },
        "update": {
            "ids": {
                "headerSummary": { "text": summary },
                "sshList": list_update,
                "sshFooterInfo": { "text": footer_info }
            }
        }
    })
}

pub async fn cmd_ssh_ui_activate(keep_select: &str, focus_search: bool) -> Result<Value> {
    let _ = record_ui_tab_state("ssh");
    let cfg = AppConfig::load()?;
    let all_hosts = discover_ssh_hosts()?;
    let (gpu_map, warm) = peek_warm_gpu_map().await;
    let visible_count = sort_visible_hosts(&all_hosts, &cfg).len();
    let visible_rows = visible_count.clamp(3, 10) as u32;
    let ssh_list_h = visible_rows * 46 + visible_rows.saturating_sub(1) * 3 + 2;
    let ssh_win_h = (144 + ssh_list_h).clamp(320, 640);

    let mut act = build_ssh_main_update(&all_hosts, &cfg, &gpu_map, warm, keep_select);
    act["variables"]["active_tab"] = json!("ssh");
    act["variables"]["initialized"] = json!("1");
    act["variables"]["rack_height"] = json!(ssh_win_h.to_string());
    act["pulse"] = json!({ "interval": 0 });
    act["window"] = json!({
        "resize": {
            "width": 840,
            "height": ssh_win_h
        }
    });

    if let Some(ids) = act["update"]["ids"].as_object_mut() {
        ids.insert("gpuPane".into(), json!({ "hidden": true }));
        ids.insert("sshPane".into(), json!({ "hidden": false }));
        ids.insert("tabGpu".into(), json!({ "background": Value::Null }));
        ids.insert(
            "tabGpuBtn".into(),
            json!({
                "contenttintcolour": "secondaryLabelColor",
                "font": { "size": 12, "weight": "medium" }
            }),
        );
        ids.insert("tabSys".into(), json!({ "background": Value::Null }));
        ids.insert(
            "tabSysBtn".into(),
            json!({
                "contenttintcolour": "secondaryLabelColor",
                "font": { "size": 12, "weight": "medium" }
            }),
        );
        ids.insert(
            "tabSsh".into(),
            json!({ "background": "controlAccentColor" }),
        );
        ids.insert(
            "tabSshBtn".into(),
            json!({
                "contenttintcolour": "#ffffff",
                "font": { "size": 12, "weight": "semibold" }
            }),
        );
        ids.insert("manageTabBtn".into(), json!({ "text": "Manage" }));
        ids.insert("hideBtn".into(), json!({ "enabled": true }));
        ids.insert("copyBtn".into(), json!({ "enabled": true }));
        ids.insert("newWinBtn".into(), json!({ "enabled": true }));
        ids.insert("openSshBtn".into(), json!({ "enabled": false }));
        if focus_search {
            ids.insert("sshSearchField".into(), json!({ "focus": true }));
        }
    }
    Ok(act)
}

pub async fn cmd_ssh_ui_load(keep_select: &str) -> Result<Value> {
    let cfg = AppConfig::load()?;
    let all_hosts = discover_ssh_hosts()?;
    let (gpu_map, warm) = peek_warm_gpu_map().await;
    Ok(build_ssh_main_update(
        &all_hosts,
        &cfg,
        &gpu_map,
        warm,
        keep_select,
    ))
}

pub async fn cmd_ssh_ui_hide(host: &str) -> Result<Value> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    validate_host_alias(trimmed)?;

    let mut cfg = AppConfig::load()?;
    cfg.hide_ssh_host(trimmed);
    cfg.save()?;

    let all_hosts = discover_ssh_hosts()?;
    let (gpu_map, warm) = peek_warm_gpu_map().await;
    Ok(build_ssh_main_update(&all_hosts, &cfg, &gpu_map, warm, ""))
}

pub fn cmd_ssh_ui_copy(host: &str) -> Result<Value> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    validate_host_alias(trimmed)?;
    let cmd_str = format!("ssh {}", trimmed);

    if let Ok(mut child) = Command::new("/usr/bin/pbcopy")
        .stdin(Stdio::piped())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(cmd_str.as_bytes());
        }
        let _ = child.wait();
    }

    Ok(json!({
        "update": {
            "ids": {
                "sshFooterInfo": { "text": format!("Copied to clipboard: {}", cmd_str) }
            }
        },
        "notification": {
            "post": {
                "title": "SSH Command Copied",
                "text": cmd_str
            }
        }
    }))
}

fn build_manage_rows(all_hosts: &[SshHostEntry], cfg: &AppConfig) -> Vec<Value> {
    // Visible (pinned first) then hidden
    let mut ordered: Vec<&SshHostEntry> = all_hosts.iter().filter(|h| !h.is_git_host).collect();
    ordered.sort_by_key(|h| {
        let hidden = cfg.is_ssh_hidden(&h.alias);
        let pinned = cfg.is_ssh_pinned(&h.alias);
        (hidden, !pinned)
    });

    ordered
        .into_iter()
        .map(|h| {
            let hidden = cfg.is_ssh_hidden(&h.alias);
            let pinned = cfg.is_ssh_pinned(&h.alias);
            let endpoint = endpoint_string(h);
            let mut sub_parts = vec![endpoint];
            if let Some(ref pj) = h.proxy_jump {
                sub_parts.push(format!("via {}", pj));
            }
            if let Some(ref note) = h.note {
                sub_parts.push(truncate_chars(note, 38));
            }
            let sub = sub_parts.join("  ·  ");

            let (icon_src, icon_col, badge, badge_col) = if hidden {
                (
                    "eye.slash",
                    "secondaryLabelColor",
                    "HIDDEN",
                    "secondaryLabelColor",
                )
            } else if pinned {
                (
                    "star.fill",
                    "systemYellowColor",
                    "PINNED",
                    "systemYellowColor",
                )
            } else {
                (
                    "checkmark.circle.fill",
                    "systemGreenColor",
                    "SHOWN",
                    "systemGreenColor",
                )
            };

            json!({
                "uid": h.alias,
                "host": h.alias,
                "match": format!("{} {} {} {}", h.alias, sub, h.source_label, badge),
                "mIcon.image": {
                    "type": "symbol",
                    "src": icon_src,
                    "size": { "width": 16 }
                },
                "mIcon.contenttintcolour": icon_col,
                "mAlias.text": h.alias,
                "mSub.text": sub,
                "mBadge.text": badge,
                "mBadge.colour": badge_col
            })
        })
        .collect()
}

fn build_manage_list_content(
    all_hosts: &[SshHostEntry],
    cfg: &AppConfig,
    keep_select: &str,
    status_note: Option<&str>,
) -> Value {
    let rows = build_manage_rows(all_hosts, cfg);
    let non_git = all_hosts.iter().filter(|h| !h.is_git_host).count();
    let visible_count = all_hosts
        .iter()
        .filter(|h| !h.is_git_host && !cfg.is_ssh_hidden(&h.alias))
        .count();
    let count_text = if let Some(note) = status_note {
        note.to_string()
    } else {
        let audit = audit_ssh_security().ok();
        let audit_tag = match audit {
            Some(a) if a.ok => format!("~/.ssh {} · config {}", a.ssh_dir_mode, a.ssh_config_mode),
            Some(a) => format!("Warn: {}", a.issues.join("; ")),
            None => String::new(),
        };
        format!(
            "{} shown / {} hosts · {}",
            visible_count, non_git, audit_tag
        )
    };
    let count_col = if status_note.is_some() {
        "systemGreenColor"
    } else {
        "secondaryLabelColor"
    };

    let initial_sel = if !keep_select.is_empty() {
        Some(keep_select.to_string())
    } else {
        rows.first()
            .and_then(|r| r.get("uid"))
            .and_then(Value::as_str)
            .map(String::from)
    };
    let mut data_obj = json!({
        "type": "basic",
        "filter": {
            "type": "basic",
            "args": "match",
            "match": "{value:sshManageFilter.text}"
        },
        "src": rows
    });
    if let Some(sel) = initial_sel {
        data_obj["select"] = json!(sel);
    }

    json!({
        "id": "sshManageContent",
        "type": "view",
        "layout": "border",
        "padding": 16,
        "spacing": 10,
        "shortcuts": [
            {
                "shortcut": "↑",
                "action": { "type": "function", "src": "sshManageList", "args": "selectup" }
            },
            {
                "shortcut": "↓",
                "action": { "type": "function", "src": "sshManageList", "args": "selectdown" }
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
                                "text": "Manage SSH Hosts",
                                "font": { "size": 16, "weight": "semibold" }
                            },
                            {
                                "constraints": { "region": "right", "position": "centre" },
                                "id": "sshManageCount",
                                "type": "label",
                                "text": count_text,
                                "colour": count_col,
                                "font": { "size": 11 },
                                "linebreak": "truncatetail"
                            }
                        ]
                    },
                    {
                        "id": "sshManageFilter",
                        "type": "textfield",
                        "placeholder": "Filter hosts… (↑↓ move · ↩ show/hide · ⌘I edit host/port · Pin ★ · Esc done)",
                        "focus": true,
                        "textinsets": { "horizontal": 8, "vertical": 5 },
                        "events": [
                            {
                                "triggers": "changed",
                                "action": { "type": "function", "src": "sshManageList", "args": "filterdata" }
                            },
                            {
                                "triggers": "actioned",
                                "action": {
                                    "type": "script",
                                    "src": "./srvmon-run.sh",
                                    "args": ["ssh-ui-manage-toggle", "{value:sshManageList.selected.host}"]
                                }
                            }
                        ]
                    }
                ]
            },
            {
                "constraints": { "region": "centre" },
                "id": "sshManageList",
                "type": "dataview",
                "placeholder": "No SSH hosts found in ~/.ssh/config",
                "spacing": 2,
                "cell": {
                    "height": 42,
                    "init": {
                        "mCellBg.background": null,
                        "mAlias.colour": "labelColor",
                        "mSub.colour": "secondaryLabelColor"
                    },
                    "selected": {
                        "mCellBg.background": "alfredSelectedResultBackgroundColor",
                        "mAlias.colour": "alfredSelectedResultTextColor"
                    },
                    "root": {
                        "id": "mCellBg",
                        "type": "view",
                        "layout": "border",
                        "padding": 6,
                        "spacing": 10,
                        "cornerradius": 6,
                        "components": [
                            {
                                "constraints": { "region": "left", "position": "centre", "size": 20 },
                                "id": "mIcon",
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
                                        "id": "mAlias",
                                        "type": "label",
                                        "font": { "size": 13, "weight": "semibold" }
                                    },
                                    {
                                        "id": "mSub",
                                        "type": "label",
                                        "font": { "size": 11 },
                                        "colour": "secondaryLabelColor"
                                    }
                                ]
                            },
                            {
                                "constraints": { "region": "right", "position": "centre" },
                                "id": "mBadge",
                                "type": "label",
                                "font": { "size": 11, "weight": "medium" },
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
                            "args": ["ssh-ui-manage-toggle", "{value:sshManageList.selected.host}"]
                        }
                    }
                ],
                "data": data_obj
            },
            {
                "constraints": { "region": "bottom" },
                "type": "view",
                "layout": "border",
                "spacing": 8,
                "components": [
                    {
                        "constraints": { "region": "left" },
                        "type": "view",
                        "layout": "inline",
                        "direction": "horizontal",
                        "spacing": 6,
                        "components": [
                            {
                                "type": "button",
                                "text": "Pin ★",
                                "events": [
                                    {
                                        "triggers": "actioned",
                                        "action": {
                                            "type": "script",
                                            "src": "./srvmon-run.sh",
                                            "args": ["ssh-ui-manage-pin", "{value:sshManageList.selected.host}"]
                                        }
                                    }
                                ]
                            },
                            {
                                "type": "button",
                                "text": "Edit",
                                "shortcut": "⌘I",
                                "events": [
                                    {
                                        "triggers": "actioned",
                                        "action": {
                                            "type": "script",
                                            "src": "./srvmon-run.sh",
                                            "args": ["ssh-ui-edit-open", "{value:sshManageList.selected.host}"]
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
                                "text": "Show / Hide",
                                "events": [
                                    {
                                        "triggers": "actioned",
                                        "action": {
                                            "type": "script",
                                            "src": "./srvmon-run.sh",
                                            "args": ["ssh-ui-manage-toggle", "{value:sshManageList.selected.host}"]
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
                                            "src": { "sheet": { "close": "sshManageSheet" } }
                                        }
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        ]
    })
}

fn build_edit_host_content(entry: &SshHostEntry) -> Value {
    let save_action = json!({
        "type": "script",
        "src": "./srvmon-run.sh",
        "args": [
            "ssh-ui-edit-save",
            entry.alias,
            "{value:editAlias.text}",
            "{value:editHostname.text}",
            "{value:editUser.text}",
            "{value:editPort.text}",
            "{value:editIdentity.text}",
            "{value:editProxyJump.text}"
        ]
    });

    let pj_placeholder = match (&entry.explicit_proxy_jump, &entry.proxy_jump) {
        (None, Some(auto)) => format!("{} (leave blank to keep auto rule)", auto),
        _ => "optional (e.g. bastion)".to_string(),
    };

    let make_field = |id: &str, text: String, placeholder: &str, focus: bool| -> Value {
        let mut field = json!({
            "id": id,
            "type": "textfield",
            "text": text,
            "placeholder": placeholder,
            "textinsets": { "horizontal": 8, "vertical": 4 },
            "events": [
                {
                    "triggers": "actioned",
                    "action": save_action
                }
            ]
        });
        if focus {
            field["focus"] = json!(true);
        }
        field
    };

    json!({
        "id": "sshManageContent",
        "type": "view",
        "layout": "border",
        "padding": 16,
        "spacing": 12,
        "components": [
            {
                "constraints": { "region": "top" },
                "type": "view",
                "layout": "border",
                "components": [
                    {
                        "constraints": { "region": "left" },
                        "type": "view",
                        "layout": "inline",
                        "direction": "vertical",
                        "spacing": 2,
                        "components": [
                            {
                                "type": "label",
                                "text": format!("Edit SSH Host — {}", entry.alias),
                                "font": { "size": 16, "weight": "semibold" }
                            },
                            {
                                "type": "label",
                                "text": format!("Source: {} (atomic 0600 write + OpenSSH config validation)", entry.source_label),
                                "colour": "secondaryLabelColor",
                                "font": { "size": 11 }
                            }
                        ]
                    }
                ]
            },
            {
                "constraints": { "region": "centre" },
                "type": "view",
                "layout": "form",
                "spacing": 9,
                "components": [
                    { "type": "label", "text": "Host Alias:", "constraints": { "position": "right" } },
                    make_field("editAlias", entry.alias.clone(), "e.g. gpu-node-1", true),

                    { "type": "label", "text": "HostName / IP:", "constraints": { "position": "right" } },
                    make_field("editHostname", entry.hostname.clone().unwrap_or_default(), "e.g. 192.0.2.10", false),

                    { "type": "label", "text": "User:", "constraints": { "position": "right" } },
                    make_field("editUser", entry.user.clone().unwrap_or_default(), "e.g. alice", false),

                    { "type": "label", "text": "Port:", "constraints": { "position": "right" } },
                    make_field("editPort", entry.port.map(|p| p.to_string()).unwrap_or_else(|| "22".to_string()), "22", false),

                    { "type": "label", "text": "IdentityFile:", "constraints": { "position": "right" } },
                    make_field("editIdentity", entry.identity_file.clone().unwrap_or_default(), "optional (e.g. ~/.ssh/id_ed25519)", false),

                    { "type": "label", "text": "ProxyJump:", "constraints": { "position": "right" } },
                    make_field("editProxyJump", entry.explicit_proxy_jump.clone().unwrap_or_default(), &pj_placeholder, false)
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
                        "id": "editStatusLabel",
                        "type": "label",
                        "text": "Tip: Renaming an alias also updates Match / ProxyJump rules & GPU Monitor selection.",
                        "font": { "size": 11 },
                        "colour": "secondaryLabelColor",
                        "linebreak": "truncatetail"
                    },
                    {
                        "type": "view",
                        "layout": "border",
                        "components": [
                            {
                                "constraints": { "region": "left" },
                                "type": "button",
                                "text": "← Back",
                                "shortcut": "⌘[",
                                "events": [
                                    {
                                        "triggers": "actioned",
                                        "action": {
                                            "type": "script",
                                            "src": "./srvmon-run.sh",
                                            "args": ["ssh-ui-manage-back", entry.alias]
                                        }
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
                                        "text": "Cancel",
                                        "events": [
                                            {
                                                "triggers": "actioned",
                                                "action": {
                                                    "type": "json",
                                                    "src": { "sheet": { "close": "sshManageSheet" } }
                                                }
                                            }
                                        ]
                                    },
                                    {
                                        "type": "button",
                                        "text": "Save Changes",
                                        "shortcut": "⌘S",
                                        "events": [
                                            {
                                                "triggers": "actioned",
                                                "action": save_action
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
    })
}

pub fn cmd_ssh_ui_manage_open() -> Result<Value> {
    let cfg = AppConfig::load()?;
    let all_hosts = discover_ssh_hosts()?;

    Ok(json!({
        "sheet": {
            "id": "sshManageSheet",
            "closeonescape": true,
            "root": {
                "id": "sshManageSheetRoot",
                "type": "view",
                "layout": "stack",
                "constraints": { "size": { "width": 640, "height": 440 } },
                "components": [
                    build_manage_list_content(&all_hosts, &cfg, "", None)
                ]
            }
        }
    }))
}

pub fn cmd_ssh_ui_manage_back(keep_select: &str) -> Result<Value> {
    let cfg = AppConfig::load()?;
    let all_hosts = discover_ssh_hosts()?;
    Ok(json!({
        "replace": {
            "ids": {
                "sshManageContent": build_manage_list_content(&all_hosts, &cfg, keep_select, None)
            }
        }
    }))
}

pub fn cmd_ssh_ui_edit_open(host: &str) -> Result<Value> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    let all_hosts = discover_ssh_hosts()?;
    let Some(entry) = all_hosts.iter().find(|h| h.alias == trimmed) else {
        return Ok(json!({
            "update": {
                "ids": {
                    "sshManageCount": {
                        "text": format!("Host '{}' not found", trimmed),
                        "colour": "systemRedColor"
                    }
                }
            }
        }));
    };

    Ok(json!({
        "replace": {
            "ids": {
                "sshManageContent": build_edit_host_content(entry)
            }
        }
    }))
}

#[allow(clippy::too_many_arguments)]
pub async fn cmd_ssh_ui_edit_save(
    original_alias: &str,
    new_alias: &str,
    hostname: &str,
    user: &str,
    port_str: &str,
    identity_file: &str,
    proxy_jump: &str,
) -> Value {
    let parsed = (|| -> Result<(EditSshHostRequest, String)> {
        let port = validate_port(port_str)?;
        let idf = validate_identity_file(identity_file)?;
        let pj = validate_proxy_jump(proxy_jump)?;
        let req = EditSshHostRequest {
            original_alias: original_alias.trim().to_string(),
            new_alias: new_alias.trim().to_string(),
            hostname: hostname.trim().to_string(),
            user: user.trim().to_string(),
            port,
            identity_file: idf,
            proxy_jump: pj,
        };
        let msg = edit_ssh_host(&req)?;
        Ok((req, msg))
    })();

    match parsed {
        Ok((req, msg)) => {
            let mut cfg = AppConfig::load().unwrap_or_default();
            if cfg.rename_host(&req.original_alias, &req.new_alias) {
                let _ = cfg.save();
            }
            // If this host is monitored in GPU Monitor and daemon is already running, refresh it without auto-spawning
            if cfg.is_selected(&req.new_alias) {
                let _ = send_request(
                    &IpcRequest::GetSnapshot {
                        force_refresh: true,
                        wait_ms: 0,
                    },
                    false,
                )
                .await;
            }

            let all_hosts = discover_ssh_hosts().unwrap_or_default();
            let (gpu_map, warm) = peek_warm_gpu_map().await;
            let mut upd = build_ssh_main_update(&all_hosts, &cfg, &gpu_map, warm, &req.new_alias);
            upd["update"]["ids"]["sshFooterInfo"] = json!({ "text": msg });
            let short_note = if req.new_alias != req.original_alias {
                format!(
                    "Saved: {} → {} (:{})",
                    req.original_alias, req.new_alias, req.port
                )
            } else {
                format!("Saved: {} (:{})", req.new_alias, req.port)
            };
            upd["replace"] = json!({
                "ids": {
                    "sshManageContent": build_manage_list_content(&all_hosts, &cfg, &req.new_alias, Some(&short_note))
                }
            });
            upd
        }
        Err(e) => json!({
            "update": {
                "ids": {
                    "editStatusLabel": {
                        "text": format!("Error: {}", e),
                        "colour": "systemRedColor"
                    }
                }
            }
        }),
    }
}

async fn refresh_manage_and_main(cfg: &AppConfig, keep_select: &str) -> Result<Value> {
    let all_hosts = discover_ssh_hosts()?;
    let (gpu_map, warm) = peek_warm_gpu_map().await;
    let main_upd = build_ssh_main_update(&all_hosts, cfg, &gpu_map, warm, "");
    let manage_rows = build_manage_rows(&all_hosts, cfg);
    let non_git = all_hosts.iter().filter(|h| !h.is_git_host).count();
    let visible_count = all_hosts
        .iter()
        .filter(|h| !h.is_git_host && !cfg.is_ssh_hidden(&h.alias))
        .count();

    let mut ids = main_upd["update"]["ids"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    ids.insert(
        "sshManageCount".into(),
        json!({
            "text": format!("{} shown / {} hosts", visible_count, non_git),
            "colour": "secondaryLabelColor"
        }),
    );
    ids.insert(
        "sshManageList".into(),
        json!({
            "data": {
                "src": manage_rows,
                "select": keep_select
            }
        }),
    );

    Ok(json!({
        "variables": main_upd["variables"],
        "update": { "ids": ids }
    }))
}

pub async fn cmd_ssh_ui_manage_toggle(host: &str) -> Result<Value> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    validate_host_alias(trimmed)?;

    let mut cfg = AppConfig::load()?;
    cfg.toggle_ssh_hidden(trimmed);
    cfg.save()?;
    refresh_manage_and_main(&cfg, trimmed).await
}

pub async fn cmd_ssh_ui_manage_pin(host: &str) -> Result<Value> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    validate_host_alias(trimmed)?;

    let mut cfg = AppConfig::load()?;
    cfg.toggle_ssh_pinned(trimmed);
    cfg.save()?;
    refresh_manage_and_main(&cfg, trimmed).await
}

pub fn cmd_ssh_ui_add_open() -> Value {
    let default_user = std::env::var("USER").unwrap_or_default();
    json!({
        "sheet": {
            "id": "sshAddSheet",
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
                                "text": "Saved to ~/.ssh/config.d/srvmon.conf (mode 0600, shared with terminal & Server Monitor)",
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
                                "text": "Also enable in GPU Monitor",
                                "checked": false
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
                                                            "src": { "sheet": { "close": "sshAddSheet" } }
                                                        }
                                                    }
                                                ]
                                            },
                                            {
                                                "type": "button",
                                                "text": "Save Host",
                                                "events": [
                                                    {
                                                        "triggers": "actioned",
                                                        "action": {
                                                            "type": "script",
                                                            "async": true,
                                                            "src": "./srvmon-run.sh",
                                                            "args": [
                                                                "ssh-ui-add-save",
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

#[allow(clippy::too_many_arguments)]
pub async fn cmd_ssh_ui_add_save(
    alias: &str,
    hostname: &str,
    user: &str,
    port_str: &str,
    identity_file: &str,
    proxy_jump: &str,
    trust_key: bool,
    monitor_gpu: bool,
) -> Value {
    let _ = cmd_ui_add_check; // shared with GPU monitor add flow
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
            cfg.ssh_hidden_hosts.retain(|h| h != &req.alias);
            if monitor_gpu {
                cfg.enable_host(&req.alias);
            }
            let _ = cfg.save();

            let all_hosts = discover_ssh_hosts().unwrap_or_default();
            let (gpu_map, warm) = peek_warm_gpu_map().await;
            let mut upd = build_ssh_main_update(&all_hosts, &cfg, &gpu_map, warm, &req.alias);
            upd["sheet"] = json!({ "close": "sshAddSheet" });
            upd["update"]["ids"]["sshFooterInfo"] = json!({ "text": msg });
            upd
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
