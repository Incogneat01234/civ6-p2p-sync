use crate::{embedded_mod, oos_watch, updater};
use civ6_protocol::HookSessionConfig;
use serde::Serialize;
use std::fs;

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticReport {
    pub title: String,
    pub scrubbed_markdown: String,
    pub github_issue_url: String,
    pub was_truncated_for_url: bool,
}

/// Scrubs Windows usernames, SteamID64s, IPv4 addresses, and email addresses from text.
pub fn scrub_pii(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    // 1. Scrub C:\Users\<name>
    let mut rest = input;
    while let Some(idx) = find_users_prefix(rest) {
        out.push_str(&rest[..idx]);
        out.push_str("%USERPROFILE%");
        let after = &rest[idx + 9..]; // after "C:\Users\" or "c:/users/"
        let end = after
            .find(|c: char| c == '\\' || c == '/' || c.is_whitespace() || c == '"' || c == '\'')
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);

    // 2. Scrub token-by-token: SteamID64 (7656119...), IPv4, email addresses
    let mut cleaned = String::with_capacity(out.len());
    for line in out.lines() {
        let mut first = true;
        for tok in line.split(' ') {
            if !first {
                cleaned.push(' ');
            }
            first = false;
            if is_steam_id64(tok) {
                cleaned.push_str("STEAM_ID");
            } else if is_ipv4_like(tok) && !tok.contains("127.0.0.") {
                cleaned.push_str("REDACTED_IP");
            } else if tok.contains('@') && tok.contains('.') {
                cleaned.push_str("REDACTED_EMAIL");
            } else {
                cleaned.push_str(tok);
            }
        }
        cleaned.push('\n');
    }
    cleaned
}

fn find_users_prefix(s: &str) -> Option<usize> {
    let lower = s.to_ascii_lowercase();
    lower
        .find("c:\\users\\")
        .or_else(|| lower.find("c:/users/"))
}

fn is_steam_id64(tok: &str) -> bool {
    let trimmed = tok.trim_matches(|c: char| !c.is_ascii_digit());
    trimmed.len() == 17 && trimmed.starts_with("7656119")
}

fn is_ipv4_like(tok: &str) -> bool {
    let trimmed = tok.trim_matches(|c: char| !c.is_ascii_digit() && c != '.');
    let parts: Vec<&str> = trimmed.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.parse::<u8>().is_ok())
}

fn tail_lines(path: &std::path::Path, max_lines: usize, filter: Option<&str>) -> String {
    let Ok(content) = fs::read_to_string(path) else {
        return "(file not found)".to_string();
    };
    let lines: Vec<&str> = content
        .lines()
        .filter(|l| match filter {
            Some(pat) => l.contains(pat),
            None => true,
        })
        .collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

/// Builds a sanitized diagnostic report + pre-filled GitHub `issues/new` URL (staying safely under 5 KB).
pub fn build_github_report(
    kind: &str,
    summary: &str,
    mod_summary_lines: &[String],
) -> DiagnosticReport {
    let repo = updater::configured_repo();
    let title = format!(
        "[{}] v{}: {}",
        kind,
        updater::CURRENT_VERSION,
        if summary.trim().is_empty() {
            "Desync / Mod Compatibility Report"
        } else {
            summary.trim()
        }
    );

    let hook_log_path = HookSessionConfig::default_config_path()
        .parent()
        .unwrap()
        .join("hook.log");
    let hook_tail = tail_lines(&hook_log_path, 25, None);
    let net_tail = oos_watch::find_net_log()
        .map(|p| tail_lines(&p, 35, Some("sync")))
        .unwrap_or_else(|| "(net_message_debug.log not found)".to_string());
    let lua_tail = embedded_mod::find_lua_log()
        .map(|p| tail_lines(&p, 20, Some("[C6P2P]")))
        .unwrap_or_else(|| "(Lua.log not found)".to_string());

    let raw_md = format!(
        "## Environment\n- Launcher: `v{}`\n- OS: `{}`\n\n## Active Mods & Audit\n{}\n\n## hook.log (tail)\n```\n{}\n```\n\n## net_message_debug.log (sync lines)\n```\n{}\n```\n\n## Lua.log ([C6P2P] markers)\n```\n{}\n```\n",
        updater::CURRENT_VERSION,
        std::env::consts::OS,
        if mod_summary_lines.is_empty() {
            "- (none)".to_string()
        } else {
            mod_summary_lines.join("\n")
        },
        hook_tail,
        net_tail,
        lua_tail
    );

    let scrubbed_markdown = scrub_pii(&raw_md);
    let url_body = if scrubbed_markdown.len() > 2800 {
        format!(
            "{}\n\n*(Truncated for URL limit — click 'Copy Full Report' in Civ6P2P and paste below.)*",
            &scrubbed_markdown[..2800]
        )
    } else {
        scrubbed_markdown.clone()
    };
    let was_truncated_for_url = scrubbed_markdown.len() > 2800;

    let github_issue_url = format!(
        "https://github.com/{}/issues/new?title={}&body={}",
        repo,
        url_encode(&title),
        url_encode(&url_body)
    );

    DiagnosticReport {
        title,
        scrubbed_markdown,
        github_issue_url,
        was_truncated_for_url,
    }
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            b'\n' => out.push_str("%0A"),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_user_paths_steam_ids_and_ips() {
        let raw = r"Path C:\Users\thoma\Documents\file.lua steam=76561198012345678 ip=192.168.1.44 loop=127.0.0.2 email=test@example.com";
        let clean = scrub_pii(raw);
        assert!(!clean.contains("thoma"));
        assert!(clean.contains("%USERPROFILE%"));
        assert!(!clean.contains("76561198012345678"));
        assert!(!clean.contains("192.168.1.44"));
        assert!(clean.contains("127.0.0.2"));
        assert!(!clean.contains("test@example.com"));
    }
}
