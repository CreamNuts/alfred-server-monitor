use crate::config::{ensure_private_dir, home_dir, runtime_dir, write_private_file};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshHostEntry {
    pub alias: String,
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub proxy_jump: Option<String>,
    pub explicit_proxy_jump: Option<String>,
    pub identity_file: Option<String>,
    pub note: Option<String>,
    pub source_label: String,
    pub source_path: PathBuf,
    pub is_git_host: bool,
}

#[derive(Debug, Clone)]
pub struct AddSshHostRequest {
    pub alias: String,
    pub hostname: String,
    pub user: String,
    pub port: u16,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
    pub trust_host_key: bool,
}

#[derive(Debug, Clone)]
pub struct EditSshHostRequest {
    pub original_alias: String,
    pub new_alias: String,
    pub hostname: String,
    pub user: String,
    pub port: u16,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityAudit {
    pub ok: bool,
    pub issues: Vec<String>,
    pub ssh_dir_mode: String,
    pub ssh_config_mode: String,
    pub runtime_dir_mode: String,
}

pub fn ssh_dir() -> Result<PathBuf> {
    Ok(home_dir()?.join(".ssh"))
}

pub fn ssh_config_path() -> Result<PathBuf> {
    Ok(ssh_dir()?.join("config"))
}

pub fn managed_conf_path() -> Result<PathBuf> {
    Ok(ssh_dir()?.join("config.d").join("srvmon.conf"))
}

pub fn validate_host_alias(alias: &str) -> Result<()> {
    let trimmed = alias.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        bail!("Host alias must be 1–64 characters");
    }
    let bytes = trimmed.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        bail!("Host alias must start with a letter or digit (cannot start with '-')");
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        bail!("Host alias may only contain letters, digits, '.', '_', and '-'");
    }
    Ok(())
}

pub fn validate_hostname(hostname: &str) -> Result<()> {
    let trimmed = hostname.trim();
    if trimmed.is_empty() || trimmed.len() > 253 {
        bail!("HostName / IP must be 1–253 characters");
    }
    if trimmed.starts_with('-') {
        bail!("HostName cannot start with '-'");
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'_'))
    {
        bail!("HostName contains invalid characters");
    }
    Ok(())
}

pub fn validate_username(user: &str) -> Result<()> {
    let trimmed = user.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        bail!("User must be 1–64 characters");
    }
    if trimmed.starts_with('-') {
        bail!("User cannot start with '-'");
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        bail!("User contains invalid characters");
    }
    Ok(())
}

pub fn validate_port(port_str: &str) -> Result<u16> {
    let trimmed = port_str.trim();
    if trimmed.is_empty() {
        return Ok(22);
    }
    let port: u16 = trimmed
        .parse()
        .context("Port must be a number between 1 and 65535")?;
    if port == 0 {
        bail!("Port must be between 1 and 65535");
    }
    Ok(port)
}

pub fn validate_identity_file(path: &str) -> Result<Option<String>> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.starts_with('-') {
        bail!("IdentityFile cannot start with '-'");
    }
    if trimmed
        .bytes()
        .any(|b| b < 0x20 || matches!(b, b'\n' | b'\r' | b'"' | b'\'' | b'`' | b'$' | b';'))
    {
        bail!("IdentityFile contains disallowed characters");
    }
    Ok(Some(trimmed.to_string()))
}

pub fn validate_proxy_jump(jump: &str) -> Result<Option<String>> {
    let trimmed = jump.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.starts_with('-') {
        bail!("ProxyJump cannot start with '-'");
    }
    for hop in trimmed.split(',') {
        let hop = hop.trim();
        if hop.is_empty() || hop.starts_with('-') {
            bail!("Invalid ProxyJump hop");
        }
        if !hop
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@' | b':'))
        {
            bail!("ProxyJump contains invalid characters");
        }
    }
    Ok(Some(trimmed.to_string()))
}

fn is_git_host(alias: &str, hostname: Option<&str>) -> bool {
    let candidates = [Some(alias), hostname];
    for c in candidates.into_iter().flatten() {
        let lower = c.to_ascii_lowercase();
        if lower == "github.com"
            || lower.ends_with(".github.com")
            || lower == "gitlab.com"
            || lower == "bitbucket.org"
            || lower == "ssh.dev.azure.com"
        {
            return true;
        }
    }
    false
}

fn expand_tilde(path: &str, home: &Path) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else if path == "~" {
        home.to_path_buf()
    } else {
        PathBuf::from(path)
    }
}

fn expand_include_pattern(pattern: &str, ssh_root: &Path, home: &Path) -> Vec<PathBuf> {
    let base_path = if pattern.starts_with('/') || pattern.starts_with('~') {
        expand_tilde(pattern, home)
    } else {
        ssh_root.join(pattern)
    };
    let s = base_path.to_string_lossy();
    if !s.contains('*') && !s.contains('?') {
        return if base_path.is_file() {
            vec![base_path]
        } else {
            Vec::new()
        };
    }

    // Simple single-directory wildcard expansion (e.g., ~/.ssh/config.d/*.conf)
    let Some(parent) = base_path.parent() else {
        return Vec::new();
    };
    let Some(file_pat) = base_path.file_name().and_then(|f| f.to_str()) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };

    let mut matched = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        if let Some(name) = p.file_name().and_then(|n| n.to_str())
            && simple_glob_match(file_pat, name)
        {
            matched.push(p);
        }
    }
    matched.sort();
    matched
}

fn simple_glob_match(pattern: &str, text: &str) -> bool {
    if pattern == "*" {
        return !text.starts_with('.');
    }
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        text.starts_with(prefix)
            && text.ends_with(suffix)
            && text.len() >= prefix.len() + suffix.len()
    } else {
        pattern == text
    }
}

fn friendly_source_label(path: &Path, ssh_root: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(ssh_root) {
        format!("~/.ssh/{}", rel.display())
    } else {
        path.display().to_string()
    }
}

pub fn discover_ssh_hosts() -> Result<Vec<SshHostEntry>> {
    let home = home_dir()?;
    let ssh_root = home.join(".ssh");
    let main_cfg = ssh_root.join("config");
    let mut visited = HashSet::new();
    let mut seen_aliases = HashSet::new();
    let mut out = Vec::new();
    let mut match_proxy_jumps: Vec<(Vec<String>, String)> = Vec::new();

    if main_cfg.exists() {
        parse_config_file(
            &main_cfg,
            &ssh_root,
            &home,
            &mut visited,
            &mut seen_aliases,
            &mut out,
            &mut match_proxy_jumps,
        )?;
    }

    // Annotate ProxyJump from `Match originalhost a,b,c ...` rules for display
    for (hosts, jump) in match_proxy_jumps {
        for entry in &mut out {
            if entry.proxy_jump.is_none() && hosts.iter().any(|h| h == &entry.alias) {
                entry.proxy_jump = Some(format!("{} (auto)", jump));
            }
        }
    }

    Ok(out)
}

fn split_directive(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    if let Some((k, v)) = trimmed.split_once('=')
        && !k.contains(char::is_whitespace)
    {
        return Some((k.trim(), v.trim()));
    }
    let idx = trimmed.find(char::is_whitespace)?;
    let key = &trimmed[..idx];
    let val = trimmed[idx..].trim();
    if val.is_empty() {
        None
    } else {
        Some((key, val))
    }
}

fn parse_config_file(
    path: &Path,
    ssh_root: &Path,
    home: &Path,
    visited: &mut HashSet<PathBuf>,
    seen_aliases: &mut HashSet<String>,
    out: &mut Vec<SshHostEntry>,
    match_proxy_jumps: &mut Vec<(Vec<String>, String)>,
) -> Result<()> {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(canonical) {
        return Ok(());
    }
    let content = match fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return Ok(()),
    };
    let source_label = friendly_source_label(path, ssh_root);

    let mut active_indices: Vec<usize> = Vec::new();
    let mut active_match_hosts: Option<Vec<String>> = None;
    let mut pending_comment: Option<String> = None;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            pending_comment = None;
            continue;
        }
        if let Some(comment) = trimmed.strip_prefix('#') {
            let c = comment.trim();
            if !c.is_empty() && !c.starts_with('=') && !c.to_ascii_lowercase().starts_with("pw:") {
                pending_comment = Some(c.to_string());
            }
            continue;
        }

        let Some((key, val)) = split_directive(trimmed) else {
            continue;
        };
        let key_lower = key.to_ascii_lowercase();

        match key_lower.as_str() {
            "include" => {
                pending_comment = None;
                for pat in val.split_whitespace() {
                    let clean_pat = pat.trim_matches('"');
                    for inc_path in expand_include_pattern(clean_pat, ssh_root, home) {
                        parse_config_file(
                            &inc_path,
                            ssh_root,
                            home,
                            visited,
                            seen_aliases,
                            out,
                            match_proxy_jumps,
                        )?;
                    }
                }
            }
            "host" => {
                active_indices.clear();
                active_match_hosts = None;
                let note = pending_comment.take();
                for token in val.split_whitespace() {
                    if token.contains('*') || token.contains('?') || token.starts_with('!') {
                        continue;
                    }
                    if validate_host_alias(token).is_err() {
                        continue;
                    }
                    if seen_aliases.insert(token.to_string()) {
                        let idx = out.len();
                        out.push(SshHostEntry {
                            alias: token.to_string(),
                            hostname: None,
                            user: None,
                            port: None,
                            proxy_jump: None,
                            explicit_proxy_jump: None,
                            identity_file: None,
                            note: note.clone(),
                            source_label: source_label.clone(),
                            source_path: path.to_path_buf(),
                            is_git_host: is_git_host(token, None),
                        });
                        active_indices.push(idx);
                    }
                }
            }
            "match" => {
                active_indices.clear();
                pending_comment = None;
                active_match_hosts = extract_match_originalhosts(val);
            }
            "hostname" => {
                for &idx in &active_indices {
                    if out[idx].hostname.is_none() {
                        out[idx].hostname = Some(val.to_string());
                        if is_git_host(&out[idx].alias, Some(val)) {
                            out[idx].is_git_host = true;
                        }
                    }
                }
            }
            "user" => {
                for &idx in &active_indices {
                    if out[idx].user.is_none() {
                        out[idx].user = Some(val.to_string());
                    }
                }
            }
            "port" => {
                if let Ok(p) = val.parse::<u16>() {
                    for &idx in &active_indices {
                        if out[idx].port.is_none() {
                            out[idx].port = Some(p);
                        }
                    }
                }
            }
            "proxyjump" => {
                for &idx in &active_indices {
                    if out[idx].proxy_jump.is_none() {
                        out[idx].proxy_jump = Some(val.to_string());
                        out[idx].explicit_proxy_jump = Some(val.to_string());
                    }
                }
                if let Some(ref mh) = active_match_hosts {
                    match_proxy_jumps.push((mh.clone(), val.to_string()));
                }
            }
            "identityfile" => {
                for &idx in &active_indices {
                    if out[idx].identity_file.is_none() {
                        out[idx].identity_file = Some(val.to_string());
                    }
                }
            }
            _ => {}
        }
    }

    Ok(())
}

fn extract_match_originalhosts(val: &str) -> Option<Vec<String>> {
    let mut tokens = val.split_whitespace();
    while let Some(tok) = tokens.next() {
        if (tok.eq_ignore_ascii_case("originalhost") || tok.eq_ignore_ascii_case("host"))
            && let Some(list) = tokens.next()
        {
            let hosts: Vec<String> = list
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && !s.contains('*'))
                .collect();
            if !hosts.is_empty() {
                return Some(hosts);
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct HostKeyScan {
    pub raw_lines: Vec<String>,
    pub fingerprints: Vec<String>,
}

pub fn scan_host_key(hostname: &str, port: u16, proxy_jump: Option<&str>) -> Result<HostKeyScan> {
    validate_hostname(hostname)?;
    if let Some(pj) = proxy_jump {
        validate_proxy_jump(pj)?;
    }

    let output = if let Some(pj) = proxy_jump.filter(|s| !s.trim().is_empty()) {
        // Run ssh-keyscan via already-trusted ProxyJump host (BatchMode + StrictHostKeyChecking=yes)
        let remote_cmd = format!("ssh-keyscan -T 4 -p {} -- {}", port, hostname);
        Command::new("/usr/bin/ssh")
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "ConnectTimeout=5",
                "-T",
                "-n",
                "--",
                pj,
                &remote_cmd,
            ])
            .output()
            .context("failed to execute ssh-keyscan via ProxyJump")?
    } else {
        Command::new("/usr/bin/ssh-keyscan")
            .args(["-T", "5", "-p", &port.to_string(), "--", hostname])
            .output()
            .context("failed to execute ssh-keyscan")?
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let raw_lines: Vec<String> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect();

    if raw_lines.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "Could not scan host key for {}:{} ({})",
            hostname,
            port,
            stderr.lines().next().unwrap_or("unreachable")
        );
    }

    // Compute SHA256 fingerprints via `ssh-keygen -lf -`
    let mut fingerprints = Vec::new();
    let mut child = Command::new("/usr/bin/ssh-keygen")
        .args(["-lf", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("failed to run ssh-keygen -lf -")?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(raw_lines.join("\n").as_bytes());
        let _ = stdin.write_all(b"\n");
    }
    if let Ok(out) = child.wait_with_output() {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                fingerprints.push(trimmed.to_string());
            }
        }
    }

    Ok(HostKeyScan {
        raw_lines,
        fingerprints,
    })
}

fn ensure_known_host(hostname: &str, port: u16, scan: &HostKeyScan) -> Result<bool> {
    let kh_path = ssh_dir()?.join("known_hosts");
    let existing = fs::read_to_string(&kh_path).unwrap_or_default();

    let host_pattern = if port == 22 {
        hostname.to_string()
    } else {
        format!("[{}]:{}", hostname, port)
    };

    // If an entry for this host+port already exists, do NOT silently overwrite it!
    for line in existing.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some(first_field) = t.split_whitespace().next()
            && first_field.split(',').any(|entry| entry == host_pattern)
        {
            return Ok(false);
        }
    }

    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    for line in &scan.raw_lines {
        updated.push_str(line);
        updated.push('\n');
    }
    write_private_file(&kh_path, updated.as_bytes())?;
    Ok(true)
}

fn ensure_include_in_ssh_config() -> Result<()> {
    let cfg_path = ssh_config_path()?;
    let content = fs::read_to_string(&cfg_path).unwrap_or_default();
    if content.lines().any(|l| {
        let t = l.trim().to_ascii_lowercase();
        t.starts_with("include ") && t.contains("config.d/")
    }) {
        return Ok(());
    }

    let mut updated = content;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str("\n# Managed by Alfred GPU Monitor\nInclude ~/.ssh/config.d/*.conf\n");
    write_private_file(&cfg_path, updated.as_bytes())
}

pub fn add_ssh_host(req: &AddSshHostRequest) -> Result<String> {
    validate_host_alias(&req.alias)?;
    validate_hostname(&req.hostname)?;
    validate_username(&req.user)?;
    if req.port == 0 {
        bail!("Port must be between 1 and 65535");
    }
    if let Some(ref idf) = req.identity_file {
        validate_identity_file(idf)?;
    }
    if let Some(ref pj) = req.proxy_jump {
        validate_proxy_jump(pj)?;
    }

    let existing = discover_ssh_hosts()?;
    if existing.iter().any(|h| h.alias == req.alias) {
        bail!("Host alias '{}' already exists in SSH config", req.alias);
    }

    let mut key_note = String::new();
    if req.trust_host_key {
        match scan_host_key(&req.hostname, req.port, req.proxy_jump.as_deref()) {
            Ok(scan) => {
                let added = ensure_known_host(&req.hostname, req.port, &scan)?;
                if added {
                    let fp = scan
                        .fingerprints
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "verified".to_string());
                    key_note = format!(" · Host key added ({})", fp);
                } else {
                    key_note = " · Host key already in known_hosts".to_string();
                }
            }
            Err(e) => {
                key_note = format!(" · Host key scan skipped ({})", e);
            }
        }
    }

    let conf_dir = ssh_dir()?.join("config.d");
    ensure_private_dir(&conf_dir)?;
    ensure_include_in_ssh_config()?;

    let managed = managed_conf_path()?;
    let mut content = fs::read_to_string(&managed)
        .unwrap_or_else(|_| "# Hosts added via Alfred GPU Monitor\n".to_string());
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(&format!("\nHost {}\n", req.alias.trim()));
    content.push_str(&format!("  HostName {}\n", req.hostname.trim()));
    content.push_str(&format!("  User {}\n", req.user.trim()));
    content.push_str(&format!("  Port {}\n", req.port));
    if let Some(ref idf) = req.identity_file
        && !idf.trim().is_empty()
    {
        content.push_str(&format!("  IdentityFile {}\n", idf.trim()));
    }
    if let Some(ref pj) = req.proxy_jump
        && !pj.trim().is_empty()
    {
        content.push_str(&format!("  ProxyJump {}\n", pj.trim()));
    }

    write_private_file(&managed, content.as_bytes())?;
    Ok(format!(
        "Added '{}' ({}@{}:{}) to ~/.ssh/config.d/srvmon.conf{}",
        req.alias.trim(),
        req.user.trim(),
        req.hostname.trim(),
        req.port,
        key_note
    ))
}

fn collect_all_config_files(
    path: &Path,
    ssh_root: &Path,
    home: &Path,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(canonical) || !path.is_file() {
        return;
    }
    out.push(path.to_path_buf());
    let Ok(content) = fs::read_to_string(path) else {
        return;
    };
    for line in content.lines() {
        if let Some((key, val)) = split_directive(line)
            && key.eq_ignore_ascii_case("include")
        {
            for pat in val.split_whitespace() {
                let clean = pat.trim_matches('"');
                for inc in expand_include_pattern(clean, ssh_root, home) {
                    collect_all_config_files(&inc, ssh_root, home, visited, out);
                }
            }
        }
    }
}

fn rewrite_match_line_alias(line: &str, old_alias: &str, new_alias: &str) -> (String, bool) {
    let trimmed = line.trim_start();
    let indent_len = line.len() - trimmed.len();
    let indent = &line[..indent_len];

    // Tokenize carefully while preserving quoted exec strings intact
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in trimmed.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            cur.push(ch);
        } else if ch.is_whitespace() && !in_quotes {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }

    if parts.is_empty() || !parts[0].eq_ignore_ascii_case("match") {
        return (line.to_string(), false);
    }

    let mut changed = false;
    let mut i = 1;
    while i + 1 < parts.len() {
        if parts[i].eq_ignore_ascii_case("originalhost") || parts[i].eq_ignore_ascii_case("host") {
            let new_list: Vec<String> = parts[i + 1]
                .split(',')
                .map(|tok| {
                    if tok == old_alias {
                        changed = true;
                        new_alias.to_string()
                    } else {
                        tok.to_string()
                    }
                })
                .collect();
            parts[i + 1] = new_list.join(",");
            i += 2;
        } else {
            i += 1;
        }
    }

    if changed {
        (format!("{}{}", indent, parts.join(" ")), true)
    } else {
        (line.to_string(), false)
    }
}

fn rewrite_proxyjump_hop(hop: &str, old_alias: &str, new_alias: &str) -> (String, bool) {
    // Handles `alias`, `user@alias`, `alias:port`, `user@alias:port`
    let (user_part, rest) = match hop.split_once('@') {
        Some((u, r)) => (Some(u), r),
        None => (None, hop),
    };
    let (host_part, port_part) = match rest.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') && p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p)),
        _ => (rest, None),
    };
    if host_part != old_alias {
        return (hop.to_string(), false);
    }
    let mut rebuilt = String::new();
    if let Some(u) = user_part {
        rebuilt.push_str(u);
        rebuilt.push('@');
    }
    rebuilt.push_str(new_alias);
    if let Some(p) = port_part {
        rebuilt.push(':');
        rebuilt.push_str(p);
    }
    (rebuilt, true)
}

fn rewrite_alias_references_in_content(
    content: &str,
    old_alias: &str,
    new_alias: &str,
) -> (String, bool) {
    if old_alias == new_alias {
        return (content.to_string(), false);
    }
    let had_trailing_nl = content.ends_with('\n');
    let mut changed = false;
    let mut out_lines: Vec<String> = Vec::new();

    for line in content.lines() {
        if let Some((key, val)) = split_directive(line) {
            if key.eq_ignore_ascii_case("match") {
                let (rewritten, c) = rewrite_match_line_alias(line, old_alias, new_alias);
                if c {
                    changed = true;
                }
                out_lines.push(rewritten);
                continue;
            }
            if key.eq_ignore_ascii_case("proxyjump") {
                let indent_len = line.len() - line.trim_start().len();
                let indent = &line[..indent_len];
                let mut hop_changed = false;
                let hops: Vec<String> = val
                    .split(',')
                    .map(|h| {
                        let (nh, c) = rewrite_proxyjump_hop(h.trim(), old_alias, new_alias);
                        if c {
                            hop_changed = true;
                        }
                        nh
                    })
                    .collect();
                if hop_changed {
                    changed = true;
                    out_lines.push(format!("{}{} {}", indent, key, hops.join(",")));
                    continue;
                }
            }
        }
        out_lines.push(line.to_string());
    }

    let mut result = out_lines.join("\n");
    if had_trailing_nl {
        result.push('\n');
    }
    (result, changed)
}

fn rewrite_host_block_in_content(content: &str, req: &EditSshHostRequest) -> Result<String> {
    let had_trailing_nl = content.ends_with('\n');
    let lines: Vec<String> = content.lines().map(String::from).collect();

    // Locate the first `Host` line matching `req.original_alias`
    let mut target_start: Option<usize> = None;
    let mut other_aliases: Vec<String> = Vec::new();

    for (i, line) in lines.iter().enumerate() {
        if let Some((key, val)) = split_directive(line)
            && key.eq_ignore_ascii_case("host")
        {
            let toks: Vec<&str> = val.split_whitespace().collect();
            if toks.iter().any(|&t| t == req.original_alias) {
                target_start = Some(i);
                other_aliases = toks
                    .into_iter()
                    .filter(|&t| t != req.original_alias)
                    .map(String::from)
                    .collect();
                break;
            }
        }
    }

    let Some(start) = target_start else {
        bail!(
            "Could not find `Host {}` block in config file",
            req.original_alias
        );
    };

    // Find end of this Host stanza (next Host / Match / Include directive)
    let mut raw_end = lines.len();
    for (i, line) in lines.iter().enumerate().skip(start + 1) {
        if let Some((key, _)) = split_directive(line)
            && (key.eq_ignore_ascii_case("host")
                || key.eq_ignore_ascii_case("match")
                || key.eq_ignore_ascii_case("include"))
        {
            raw_end = i;
            break;
        }
    }

    // Back off trailing blank lines & comments that belong to the NEXT section/host
    let mut block_end = raw_end;
    while block_end > start + 1 {
        let t = lines[block_end - 1].trim();
        if t.is_empty() || t.starts_with('#') {
            block_end -= 1;
        } else {
            break;
        }
    }

    // Detect indentation used inside this block
    let indent = lines[start + 1..block_end]
        .iter()
        .find_map(|l| {
            let t = l.trim();
            if t.is_empty() || t.starts_with('#') {
                None
            } else {
                let n = l.len() - l.trim_start().len();
                if n > 0 {
                    Some(l[..n].to_string())
                } else {
                    None
                }
            }
        })
        .unwrap_or_else(|| "  ".to_string());

    let mut seen_hostname = false;
    let mut seen_user = false;
    let mut seen_port = false;
    let mut seen_identity = false;
    let mut seen_proxy_jump = false;

    let mut new_body: Vec<String> = Vec::new();
    for line in &lines[start + 1..block_end] {
        if let Some((key, _)) = split_directive(line) {
            match key.to_ascii_lowercase().as_str() {
                "hostname" => {
                    if !seen_hostname {
                        new_body.push(format!("{}HostName {}", indent, req.hostname.trim()));
                        seen_hostname = true;
                    }
                    continue;
                }
                "user" => {
                    if !seen_user {
                        new_body.push(format!("{}User {}", indent, req.user.trim()));
                        seen_user = true;
                    }
                    continue;
                }
                "port" => {
                    if !seen_port {
                        new_body.push(format!("{}Port {}", indent, req.port));
                        seen_port = true;
                    }
                    continue;
                }
                "identityfile" => {
                    if !seen_identity {
                        if let Some(ref idf) = req.identity_file
                            && !idf.trim().is_empty()
                        {
                            new_body.push(format!("{}IdentityFile {}", indent, idf.trim()));
                        }
                        seen_identity = true;
                    }
                    continue;
                }
                "proxyjump" => {
                    if !seen_proxy_jump {
                        if let Some(ref pj) = req.proxy_jump
                            && !pj.trim().is_empty()
                        {
                            new_body.push(format!("{}ProxyJump {}", indent, pj.trim()));
                        }
                        seen_proxy_jump = true;
                    }
                    continue;
                }
                _ => {}
            }
        }
        new_body.push(line.clone());
    }

    if !seen_hostname {
        new_body.push(format!("{}HostName {}", indent, req.hostname.trim()));
    }
    if !seen_user {
        new_body.push(format!("{}User {}", indent, req.user.trim()));
    }
    if !seen_port && req.port != 22 {
        new_body.push(format!("{}Port {}", indent, req.port));
    }
    if !seen_identity
        && let Some(ref idf) = req.identity_file
        && !idf.trim().is_empty()
    {
        new_body.push(format!("{}IdentityFile {}", indent, idf.trim()));
    }
    if !seen_proxy_jump
        && let Some(ref pj) = req.proxy_jump
        && !pj.trim().is_empty()
    {
        new_body.push(format!("{}ProxyJump {}", indent, pj.trim()));
    }

    let mut rebuilt: Vec<String> = Vec::with_capacity(lines.len() + 6);
    rebuilt.extend_from_slice(&lines[..start]);

    if other_aliases.is_empty() {
        let hdr_indent_len = lines[start].len() - lines[start].trim_start().len();
        let hdr_indent = &lines[start][..hdr_indent_len];
        rebuilt.push(format!("{}Host {}", hdr_indent, req.new_alias.trim()));
        rebuilt.extend(new_body);
    } else {
        // Multi-alias Host line: keep remaining aliases intact, split edited alias cleanly below
        let hdr_indent_len = lines[start].len() - lines[start].trim_start().len();
        let hdr_indent = &lines[start][..hdr_indent_len];
        rebuilt.push(format!("{}Host {}", hdr_indent, other_aliases.join(" ")));
        rebuilt.extend_from_slice(&lines[start + 1..block_end]);
        rebuilt.push(String::new());
        rebuilt.push(format!("{}Host {}", hdr_indent, req.new_alias.trim()));
        rebuilt.extend(new_body);
    }

    rebuilt.extend_from_slice(&lines[block_end..]);

    let mut out = rebuilt.join("\n");
    if had_trailing_nl {
        out.push('\n');
    }
    Ok(out)
}

pub fn edit_ssh_host(req: &EditSshHostRequest) -> Result<String> {
    validate_host_alias(&req.original_alias)?;
    validate_host_alias(&req.new_alias)?;
    validate_hostname(&req.hostname)?;
    validate_username(&req.user)?;
    if req.port == 0 {
        bail!("Port must be between 1 and 65535");
    }
    if let Some(ref idf) = req.identity_file {
        validate_identity_file(idf)?;
    }
    if let Some(ref pj) = req.proxy_jump {
        validate_proxy_jump(pj)?;
    }

    let existing = discover_ssh_hosts()?;
    let target = existing
        .iter()
        .find(|h| h.alias == req.original_alias)
        .with_context(|| format!("Host '{}' not found in SSH config", req.original_alias))?
        .clone();

    if req.new_alias != req.original_alias && existing.iter().any(|h| h.alias == req.new_alias) {
        bail!(
            "Host alias '{}' already exists in SSH config",
            req.new_alias
        );
    }

    let home = home_dir()?;
    let ssh_root = home.join(".ssh");
    let main_cfg = ssh_root.join("config");
    let mut visited = HashSet::new();
    let mut all_files = Vec::new();
    if main_cfg.exists() {
        collect_all_config_files(&main_cfg, &ssh_root, &home, &mut visited, &mut all_files);
    }
    if !all_files.iter().any(|p| p == &target.source_path) {
        all_files.push(target.source_path.clone());
    }

    // Prepare backups + modified file contents in memory before touching disk
    let mut originals: Vec<(PathBuf, String)> = Vec::new();
    let mut updates: Vec<(PathBuf, String)> = Vec::new();
    let mut ref_files_updated = 0usize;

    for path in &all_files {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let mut next = raw.clone();
        let mut modified = false;

        if path == &target.source_path {
            next = rewrite_host_block_in_content(&next, req)?;
            modified = true;
        }
        if req.new_alias != req.original_alias {
            let (rewritten, refs_changed) =
                rewrite_alias_references_in_content(&next, &req.original_alias, &req.new_alias);
            if refs_changed {
                next = rewritten;
                modified = true;
                ref_files_updated += 1;
            }
        }

        if modified && next != raw {
            originals.push((path.clone(), raw));
            updates.push((path.clone(), next));
        }
    }

    if updates.is_empty() {
        return Ok(format!("No changes for '{}'", req.new_alias));
    }

    // Save rolling pre-edit backup of main ~/.ssh/config if modified
    if let Some((_, main_orig)) = originals.iter().find(|(p, _)| p == &main_cfg) {
        let bak_dir = ssh_root.join("backups");
        let _ = ensure_private_dir(&bak_dir);
        let _ = write_private_file(&bak_dir.join("config.last-edit.bak"), main_orig.as_bytes());
    }

    // Write atomically (0600)
    for (path, content) in &updates {
        write_private_file(path, content.as_bytes())?;
    }

    // Verify OpenSSH itself parses the updated config cleanly; rollback automatically on error
    let check = Command::new("/usr/bin/ssh")
        .args(["-G", "--", req.new_alias.trim()])
        .output();
    if let Ok(out) = check
        && !out.status.success()
    {
        for (path, orig) in &originals {
            let _ = write_private_file(path, orig.as_bytes());
        }
        let err_msg = String::from_utf8_lossy(&out.stderr);
        bail!(
            "OpenSSH rejected updated config (rolled back): {}",
            err_msg.lines().next().unwrap_or("syntax error")
        );
    }

    let rename_note = if req.new_alias != req.original_alias {
        if ref_files_updated > 0 {
            format!(
                "{} → {} (+ Match/ProxyJump updated)",
                req.original_alias, req.new_alias
            )
        } else {
            format!("{} → {}", req.original_alias, req.new_alias)
        }
    } else {
        req.new_alias.clone()
    };

    Ok(format!(
        "Updated {} ({}@{}:{}) in {}",
        rename_note,
        req.user.trim(),
        req.hostname.trim(),
        req.port,
        target.source_label
    ))
}

fn mode_octal(path: &Path) -> String {
    match fs::metadata(path) {
        Ok(m) => format!("{:04o}", m.mode() & 0o7777),
        Err(_) => "missing".to_string(),
    }
}

pub fn audit_ssh_security() -> Result<SecurityAudit> {
    let sdir = ssh_dir()?;
    let scfg = ssh_config_path()?;
    let rdir = runtime_dir()?;

    let mut issues = Vec::new();

    if let Ok(m) = fs::metadata(&sdir)
        && (m.mode() & 0o077) != 0
    {
        issues.push(format!(
            "~/.ssh has loose permissions ({:04o})",
            m.mode() & 0o777
        ));
    }
    if let Ok(m) = fs::metadata(&scfg)
        && (m.mode() & 0o077) != 0
    {
        issues.push(format!(
            "~/.ssh/config has loose permissions ({:04o})",
            m.mode() & 0o777
        ));
    }
    if let Ok(raw) = fs::read_to_string(&scfg)
        && raw.lines().any(|l| {
            l.to_ascii_lowercase().contains("pw:") || l.to_ascii_lowercase().contains("password:")
        })
    {
        issues.push("Plaintext password comment detected in ~/.ssh/config".to_string());
    }
    if let Ok(m) = fs::metadata(&rdir)
        && (m.mode() & 0o077) != 0
    {
        issues.push(format!(
            "Runtime socket dir has loose permissions ({:04o})",
            m.mode() & 0o777
        ));
    }

    Ok(SecurityAudit {
        ok: issues.is_empty(),
        issues,
        ssh_dir_mode: mode_octal(&sdir),
        ssh_config_mode: mode_octal(&scfg),
        runtime_dir_mode: mode_octal(&rdir),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_option_injection_in_alias() {
        assert!(validate_host_alias("-oProxyCommand=id").is_err());
        assert!(validate_host_alias("foo bar").is_err());
        assert!(validate_host_alias("host;id").is_err());
        assert!(validate_host_alias("gpu_node_1").is_ok());
        assert!(validate_host_alias("gpu-node.01").is_ok());
    }

    #[test]
    fn rejects_bad_ports_and_proxyjump() {
        assert!(validate_port("0").is_err());
        assert!(validate_port("99999").is_err());
        assert_eq!(validate_port("2222").unwrap(), 2222);
        assert_eq!(validate_port("").unwrap(), 22);
        assert!(validate_proxy_jump("-oBad").is_err());
        assert!(validate_proxy_jump("bastion").is_ok());
    }

    #[test]
    fn rewrites_host_block_preserving_extra_directives_and_comments() {
        let sample = "\
# Web tunnel
Host app-tunnel
  HostName 198.51.100.10
  Port 2222
  User ubuntu
  IdentityFile ~/.ssh/id_ed25519
  LocalForward 9001 127.0.0.1:9001
  ExitOnForwardFailure yes

# Next server
Host other
  HostName 192.0.2.10
";
        let req = EditSshHostRequest {
            original_alias: "app-tunnel".into(),
            new_alias: "web-tunnel".into(),
            hostname: "198.51.100.20".into(),
            user: "ubuntu".into(),
            port: 2200,
            identity_file: Some("~/.ssh/id_ed25519".into()),
            proxy_jump: None,
        };
        let out = rewrite_host_block_in_content(sample, &req).unwrap();
        assert!(out.contains("Host web-tunnel\n"));
        assert!(out.contains("  HostName 198.51.100.20\n"));
        assert!(out.contains("  Port 2200\n"));
        assert!(out.contains("  LocalForward 9001 127.0.0.1:9001\n"));
        assert!(out.contains("  ExitOnForwardFailure yes\n"));
        assert!(out.contains("# Next server\nHost other\n"));
    }

    #[test]
    fn rewrites_match_originalhost_and_proxyjump_references_on_rename() {
        let sample = "\
Match originalhost bastion exec \"/sbin/route -n get 192.0.2.1\"
  HostName 192.0.2.1

Match originalhost node-a,node-b,node-c exec \"/sbin/route -n get %h\"
  ProxyJump bastion
";
        let (out1, c1) = rewrite_alias_references_in_content(sample, "node-c", "gpu-3");
        assert!(c1);
        assert!(
            out1.contains("Match originalhost node-a,node-b,gpu-3 exec \"/sbin/route -n get %h\"")
        );
        assert!(out1.contains("ProxyJump bastion"));

        let (out2, c2) = rewrite_alias_references_in_content(&out1, "bastion", "jump-1");
        assert!(c2);
        assert!(out2.contains("Match originalhost jump-1 exec \"/sbin/route -n get 192.0.2.1\""));
        assert!(out2.contains("ProxyJump jump-1"));
    }
}
