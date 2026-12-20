use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// Default GitHub repository (`owner/repo`) for auto-updates.
/// Override at runtime via `CIV6_P2P_UPDATE_REPO`.
pub const DEFAULT_UPDATE_REPO: &str = "Incogneat01234/civ6-p2p-sync";

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub download_url: Option<String>,
    pub release_notes: String,
    pub repo: String,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    body: Option<String>,
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

pub fn configured_repo() -> String {
    std::env::var("CIV6_P2P_UPDATE_REPO")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_UPDATE_REPO.to_string())
}

/// Checks GitHub Releases API for a newer version of `Civ6P2P.exe`.
pub async fn check_for_update() -> Result<UpdateInfo> {
    let repo = configured_repo();
    let url = format!("https://api.github.com/repos/{}/releases/latest", repo);
    let client = reqwest::Client::builder()
        .user_agent(format!("Civ6P2P/{}", CURRENT_VERSION))
        .timeout(std::time::Duration::from_secs(8))
        .build()?;

    let resp = client.get(&url).send().await?;
    if !resp.status().is_success() {
        bail!("GitHub API returned HTTP {} for {}", resp.status(), repo);
    }
    let rel: GhRelease = resp.json().await?;
    let latest = rel.tag_name.trim_start_matches('v').to_string();
    let update_available = is_newer_semver(&latest, CURRENT_VERSION);

    let download_url = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("Civ6P2P.exe") || a.name.eq_ignore_ascii_case("civ6-p2p.exe"))
        .map(|a| a.browser_download_url.clone());

    Ok(UpdateInfo {
        current_version: CURRENT_VERSION.to_string(),
        latest_version: latest,
        update_available: update_available && download_url.is_some(),
        download_url,
        release_notes: rel.body.unwrap_or_default(),
        repo,
    })
}

/// Downloads the new `.exe`, swaps it safely in place (Windows allows renaming a running `.exe`),
/// and spawns the updated binary.
pub async fn download_and_apply_update(download_url: &str) -> Result<PathBuf> {
    let current_exe = std::env::current_exe().context("locate current exe")?;
    let parent = current_exe.parent().context("exe parent dir")?;
    let new_exe = parent.join("Civ6P2P.exe.new");
    let old_exe = parent.join("Civ6P2P.exe.old");

    let client = reqwest::Client::builder()
        .user_agent(format!("Civ6P2P/{}", CURRENT_VERSION))
        .timeout(std::time::Duration::from_secs(120))
        .build()?;

    let bytes = client
        .get(download_url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;

    if bytes.len() < 64 * 1024 || &bytes[0..2] != b"MZ" {
        bail!("Downloaded update is not a valid Windows PE executable");
    }

    fs::write(&new_exe, &bytes)?;
    let _ = fs::remove_file(&old_exe);
    fs::rename(&current_exe, &old_exe).context("rename running exe to .old")?;
    if let Err(e) = fs::rename(&new_exe, &current_exe) {
        // Roll back if final rename fails
        let _ = fs::rename(&old_exe, &current_exe);
        return Err(e.into());
    }

    // Spawn updated binary and let caller exit cleanly
    let _ = std::process::Command::new(&current_exe).spawn();
    Ok(current_exe)
}

/// Cleans up leftover `.old` executable after a successful self-update.
pub fn cleanup_old_exe() {
    if let Ok(cur) = std::env::current_exe() {
        if let Some(parent) = cur.parent() {
            let old = parent.join("Civ6P2P.exe.old");
            if old.exists() {
                let _ = fs::remove_file(old);
            }
        }
    }
}

pub fn is_newer_semver(latest: &str, current: &str) -> bool {
    let parse = |s: &str| -> (u32, u32, u32) {
        let mut parts = s
            .split(|c: char| !c.is_ascii_digit())
            .filter(|p| !p.is_empty())
            .map(|p| p.parse::<u32>().unwrap_or(0));
        (
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
        )
    };
    parse(latest) > parse(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_semver("0.2.0", "0.1.0"));
        assert!(is_newer_semver("1.0.0", "0.9.9"));
        assert!(!is_newer_semver("0.1.0", "0.1.0"));
        assert!(!is_newer_semver("0.0.9", "0.1.0"));
    }
}
