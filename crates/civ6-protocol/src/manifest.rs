use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Extensions strictly forbidden in synced Civ 6 mod packages (security guardrail).
const FORBIDDEN_EXTENSIONS: &[&str] = &[
    "exe", "dll", "sys", "drv", "ocx", "com", "bat", "cmd", "ps1", "psm1", "vbs", "vbe",
    "js", "jse", "wsf", "wsh", "msi", "msp", "scr", "pif", "hta", "cpl", "lnk", "reg",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModManifest {
    pub mods: Vec<ModEntry>,
    pub total_bytes: u64,
    pub manifest_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModEntry {
    pub mod_id: String,
    pub name: String,
    pub version: String,
    pub folder_name: String,
    pub files: Vec<ModFileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModFileEntry {
    /// Forward-slash relative path inside the mod folder.
    pub rel_path: String,
    pub size: u64,
    pub blake3_hash: String,
}

/// Validates that a relative path has no traversal, root prefix, or forbidden executable extension.
pub fn validate_safe_rel_path(rel_path: &str) -> Result<PathBuf> {
    if rel_path.is_empty() || rel_path.contains('\0') {
        bail!("Invalid empty or null relative path");
    }
    let normalized = rel_path.replace('\\', "/");
    let p = Path::new(&normalized);
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("Path traversal or absolute path rejected: {}", rel_path);
            }
        }
    }
    if let Some(ext) = clean.extension().and_then(|e| e.to_str()) {
        let lower = ext.to_ascii_lowercase();
        if FORBIDDEN_EXTENSIONS.contains(&lower.as_str()) {
            bail!("Forbidden executable file extension rejected: {}", rel_path);
        }
    }
    Ok(clean)
}

/// Computes BLAKE3 hex hash of a file on disk.
pub fn hash_file(path: &Path) -> Result<(u64, String)> {
    let mut file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let meta = file.metadata()?;
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok((meta.len(), hasher.finalize().to_hex().to_string()))
}

/// Recursively scans a mod directory and builds a validated `ModEntry`.
pub fn scan_mod_dir(
    mod_id: String,
    name: String,
    version: String,
    mod_root: &Path,
) -> Result<ModEntry> {
    let folder_name = mod_root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&mod_id)
        .to_string();

    let mut files = Vec::new();
    collect_files_recursive(mod_root, mod_root, &mut files)?;
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    Ok(ModEntry {
        mod_id,
        name,
        version,
        folder_name,
        files,
    })
}

fn collect_files_recursive(root: &Path, cur: &Path, out: &mut Vec<ModFileEntry>) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(cur)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = entry.metadata()?;
        if meta.is_dir() {
            collect_files_recursive(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path.strip_prefix(root)?;
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            // Skip forbidden extensions silently on host scan so we never ship binaries.
            if validate_safe_rel_path(&rel_str).is_err() {
                continue;
            }
            let (size, blake3_hash) = hash_file(&path)?;
            out.push(ModFileEntry {
                rel_path: rel_str,
                size,
                blake3_hash,
            });
        }
    }
    Ok(())
}

impl ModManifest {
    pub fn from_entries(mut mods: Vec<ModEntry>) -> Self {
        mods.sort_by(|a, b| a.mod_id.cmp(&b.mod_id));
        let mut total_bytes = 0u64;
        let mut hasher = blake3::Hasher::new();
        for m in &mods {
            hasher.update(m.mod_id.as_bytes());
            hasher.update(b":");
            hasher.update(m.version.as_bytes());
            hasher.update(b"\n");
            for f in &m.files {
                total_bytes += f.size;
                hasher.update(f.rel_path.as_bytes());
                hasher.update(b"=");
                hasher.update(f.blake3_hash.as_bytes());
                hasher.update(b"\n");
            }
        }
        Self {
            mods,
            total_bytes,
            manifest_hash: hasher.finalize().to_hex().to_string(),
        }
    }

    /// Flags known multiplayer desync-causing mods in this manifest.
    pub fn audit_known_desync_risks(&self) -> Vec<(String, &'static str)> {
        let mut warnings = Vec::new();
        for m in &self.mods {
            let id_lower = m.mod_id.to_ascii_lowercase();
            let name_lower = m.name.to_ascii_lowercase();
            if id_lower == "5aceed03-8639-4a81-8cbf-03f54d543502" || name_lower.contains("quick deals") {
                warnings.push((
                    m.name.clone(),
                    "Known MP desync risk: qd_cachemanager.lua writes local cache via SetProperty() on load.",
                ));
            } else if id_lower == "36e88483-48fe-4545-b85f-bafc50dde315" || name_lower.contains("ynamp") {
                warnings.push((
                    m.name.clone(),
                    "Known MP desync risk: YnAMP map scripts use non-deterministic pairs() iteration.",
                ));
            } else if name_lower.contains("tech civic progress") {
                warnings.push((
                    m.name.clone(),
                    "Known MP desync risk: CheckOverflow.lua mutates SetResearchProgress locally.",
                ));
            }
        }
        warnings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_traversal_and_executables() {
        assert!(validate_safe_rel_path("../evil.lua").is_err());
        assert!(validate_safe_rel_path(r"..\..\Windows\win.ini").is_err());
        assert!(validate_safe_rel_path("payload.exe").is_err());
        assert!(validate_safe_rel_path("sub/hook.DLL").is_err());
        assert!(validate_safe_rel_path("run.ps1").is_err());
        assert!(validate_safe_rel_path("scripts/my_mod.lua").is_ok());
        assert!(validate_safe_rel_path("data/rules.sql").is_ok());
    }
}
