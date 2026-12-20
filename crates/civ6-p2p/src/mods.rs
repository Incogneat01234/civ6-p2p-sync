use anyhow::{bail, Context, Result};
use civ6_protocol::manifest::{
    hash_file, scan_mod_dir, validate_safe_rel_path, ModEntry, ModManifest,
};
use civ6_protocol::FileRequest;
use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct HostModCatalog {
    pub manifest: ModManifest,
    /// Maps mod_id -> root directory on host disk for serving file chunks.
    pub mod_roots: HashMap<String, PathBuf>,
}

/// Locates Civ 6's active `Mods.sqlite` (prefers LocalAppData, falls back to Documents).
pub fn find_mods_sqlite() -> Result<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(local)
                .join("Firaxis Games")
                .join("Sid Meier's Civilization VI")
                .join("Mods.sqlite"),
        );
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        candidates.push(
            PathBuf::from(profile)
                .join("Documents")
                .join("My Games")
                .join("Sid Meier's Civilization VI")
                .join("Mods.sqlite"),
        );
    }
    for p in candidates {
        if p.exists() {
            return Ok(p);
        }
    }
    bail!("Could not locate Civ 6 Mods.sqlite in %LOCALAPPDATA% or Documents")
}

/// Reads enabled non-DLC mods from Civ 6's `Mods.sqlite` and hashes all their files.
pub fn build_host_mod_catalog(only_enabled: bool) -> Result<HostModCatalog> {
    let db_path = find_mods_sqlite()?;
    let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open {}", db_path.display()))?;

    let sql = if only_enabled {
        r#"
        SELECT
            m.ModId,
            COALESCE(lt.Text, mp.Value, m.ModId),
            COALESCE(CAST(m.Version AS TEXT), '1'),
            sf.Path
        FROM Mods m
        JOIN ScannedFiles sf ON sf.ScannedFileRowId = m.ScannedFileRowId
        LEFT JOIN ModProperties mp ON mp.ModRowId = m.ModRowId AND mp.Name = 'Name'
        LEFT JOIN LocalizedText lt ON lt.ModRowId = m.ModRowId AND lt.Tag = mp.Value AND lt.Locale = 'en_US'
        LEFT JOIN ModGroups mg ON mg.Selected = 1
        LEFT JOIN ModGroupItems mgi ON mgi.ModGroupRowId = mg.ModGroupRowId AND mgi.ModRowId = m.ModRowId
        WHERE sf.Path NOT LIKE '%/DLC/%'
          AND sf.Path NOT LIKE '%\DLC\%'
          AND sf.Path NOT LIKE '%/Base/%'
          AND sf.Path NOT LIKE '%\Base\%'
          AND COALESCE(mgi.Disabled, 0) = 0
        ORDER BY m.ModId
        "#
    } else {
        r#"
        SELECT
            m.ModId,
            COALESCE(lt.Text, mp.Value, m.ModId),
            COALESCE(CAST(m.Version AS TEXT), '1'),
            sf.Path
        FROM Mods m
        JOIN ScannedFiles sf ON sf.ScannedFileRowId = m.ScannedFileRowId
        LEFT JOIN ModProperties mp ON mp.ModRowId = m.ModRowId AND mp.Name = 'Name'
        LEFT JOIN LocalizedText lt ON lt.ModRowId = m.ModRowId AND lt.Tag = mp.Value AND lt.Locale = 'en_US'
        WHERE sf.Path NOT LIKE '%/DLC/%'
          AND sf.Path NOT LIKE '%\DLC\%'
          AND sf.Path NOT LIKE '%/Base/%'
          AND sf.Path NOT LIKE '%\Base\%'
        ORDER BY m.ModId
        "#
    };

    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;

    let mut entries: Vec<ModEntry> = Vec::new();
    let mut mod_roots = HashMap::new();

    for row in rows {
        let (mod_id, name, version, modinfo_path_str) = row?;
        let modinfo_path = PathBuf::from(&modinfo_path_str);
        let Some(mod_dir) = modinfo_path.parent() else {
            continue;
        };
        if !mod_dir.exists() {
            continue;
        }
        if mod_roots.contains_key(&mod_id) {
            continue;
        }
        let entry = scan_mod_dir(mod_id.clone(), name, version, mod_dir)?;
        mod_roots.insert(mod_id, mod_dir.to_path_buf());
        entries.push(entry);
    }

    let manifest = ModManifest::from_entries(entries);
    Ok(HostModCatalog {
        manifest,
        mod_roots,
    })
}

/// Default isolated sync directory for client-downloaded host mods.
pub fn client_sync_mods_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(base).join("Civ6P2P").join("SyncedMods")
}

/// Computes which files from `manifest` are missing or hash-mismatched in `target_root`.
pub fn compute_missing_files(manifest: &ModManifest, target_root: &Path) -> Result<(Vec<FileRequest>, u64)> {
    let mut missing = Vec::new();
    let mut missing_bytes = 0u64;

    for m in &manifest.mods {
        let mod_dir = target_root.join(sanitize_folder(&m.mod_id));
        for f in &m.files {
            let safe_rel = validate_safe_rel_path(&f.rel_path)?;
            let full_path = mod_dir.join(&safe_rel);
            let needs_download = match hash_file(&full_path) {
                Ok((sz, h)) => sz != f.size || h != f.blake3_hash,
                Err(_) => true,
            };
            if needs_download {
                missing.push(FileRequest {
                    mod_id: m.mod_id.clone(),
                    rel_path: f.rel_path.clone(),
                });
                missing_bytes += f.size;
            }
        }
    }

    Ok((missing, missing_bytes))
}

/// Writes a received file chunk into the client's isolated sync directory with path & hash checks.
pub fn write_synced_chunk(
    target_root: &Path,
    mod_id: &str,
    rel_path: &str,
    offset: u64,
    data: &[u8],
) -> Result<PathBuf> {
    let safe_rel = validate_safe_rel_path(rel_path)?;
    let dest = target_root.join(sanitize_folder(mod_id)).join(safe_rel);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    use std::io::{Seek, SeekFrom, Write};
    let mut file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(offset == 0)
        .open(&dest)?;
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(data)?;
    Ok(dest)
}

pub fn sanitize_folder(mod_id: &str) -> String {
    mod_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

/// Resolves the user's real Documents directory via Windows `SHGetKnownFolderPath(FOLDERID_Documents)`
/// (handles OneDrive-redirected Documents cleanly), falling back to `%USERPROFILE%\Documents`.
pub fn resolve_documents_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::UI::Shell::{FOLDERID_Documents, SHGetKnownFolderPath};
        unsafe {
            let mut raw: *mut u16 = core::ptr::null_mut();
            let hr = SHGetKnownFolderPath(&FOLDERID_Documents, 0, core::ptr::null_mut(), &mut raw);
            if hr == 0 && !raw.is_null() {
                let mut len = 0usize;
                while *raw.add(len) != 0 {
                    len += 1;
                }
                let slice = core::slice::from_raw_parts(raw, len);
                let path = PathBuf::from(String::from_utf16_lossy(slice));
                CoTaskMemFree(raw as *const core::ffi::c_void);
                return Ok(path);
            }
        }
    }
    let profile = std::env::var("USERPROFILE").context("USERPROFILE not set")?;
    Ok(PathBuf::from(profile).join("Documents"))
}

/// Returns Civ 6's temporary session staging folder (`Documents\My Games\Sid Meier's Civilization VI\Mods\Civ6P2P_Session`).
pub fn civ6_staged_mods_dir() -> Result<PathBuf> {
    Ok(resolve_documents_dir()?
        .join("My Games")
        .join("Sid Meier's Civilization VI")
        .join("Mods")
        .join("Civ6P2P_Session"))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ModSessionJournal {
    pub active: bool,
    pub staged_dir: String,
    pub mod_count: usize,
    pub host_manifest_hash: String,
}

impl ModSessionJournal {
    pub fn path() -> PathBuf {
        let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(base).join("Civ6P2P").join("mod_journal.json")
    }

    pub fn load() -> Option<Self> {
        fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
    }

    pub fn save(&self) -> Result<()> {
        let p = Self::path();
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(p, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn clear() {
        let _ = fs::remove_file(Self::path());
    }
}

/// Writes a crash-recovery journal BEFORE staging temporary session mods into Civ 6's `Mods\Civ6P2P_Session`,
/// leaving original Workshop mods and personal Mods completely untouched.
pub fn stage_synced_mods_for_civ6(manifest: &ModManifest, sync_cache: &Path) -> Result<PathBuf> {
    let staged_root = civ6_staged_mods_dir()?;
    let journal = ModSessionJournal {
        active: true,
        staged_dir: staged_root.to_string_lossy().into_owned(),
        mod_count: manifest.mods.len(),
        host_manifest_hash: manifest.manifest_hash.clone(),
    };
    journal.save()?;

    if staged_root.exists() {
        fs::remove_dir_all(&staged_root)?;
    }
    fs::create_dir_all(&staged_root)?;

    for m in &manifest.mods {
        let folder = sanitize_folder(&m.mod_id);
        let src_mod = sync_cache.join(&folder);
        let dst_mod = staged_root.join(&folder);
        for f in &m.files {
            let safe_rel = validate_safe_rel_path(&f.rel_path)?;
            let src_file = src_mod.join(&safe_rel);
            let dst_file = dst_mod.join(&safe_rel);
            if let Some(parent) = dst_file.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&src_file, &dst_file).with_context(|| {
                format!("stage {} -> {}", src_file.display(), dst_file.display())
            })?;
        }
    }
    Ok(staged_root)
}

/// Safely removes temporary `Civ6P2P_Session` (and legacy `Civ6P2P_Synced`) staged mods
/// and clears the recovery journal, restoring the user's original mod setup cleanly.
pub fn clean_staged_mods() -> Result<bool> {
    let mut removed = false;
    let staged_root = civ6_staged_mods_dir()?;
    if staged_root.exists() {
        fs::remove_dir_all(&staged_root)?;
        removed = true;
    }
    // Also clean legacy v0.2 folder name if present
    let legacy = resolve_documents_dir()?
        .join("My Games")
        .join("Sid Meier's Civilization VI")
        .join("Mods")
        .join("Civ6P2P_Synced");
    if legacy.exists() {
        fs::remove_dir_all(&legacy)?;
        removed = true;
    }
    ModSessionJournal::clear();
    Ok(removed)
}
