use anyhow::Result;
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct ModAuditResult {
    /// True if a real gameplay desync-causing pattern was found.
    pub issues: Vec<String>,
    /// True if our built-in MP-Safety Auto-Patcher fixes all detected gameplay issues on sync.
    pub auto_patchable: bool,
    /// Summary of patches that will be applied to staged gameplay copies (originals untouched).
    pub patch_summary: Option<String>,
    /// Normalized relative paths of gameplay Lua scripts declared in `.modinfo`.
    pub gameplay_lua_paths: Vec<String>,
}

/// Parses `.modinfo` inside `mod_dir` to extract Lua files registered under `<AddGameplayScripts>`.
/// Crucially excludes FrontEnd/UI scripts (patching `math.random()` in UI context would call
/// `Game.GetRandNum()` on only one PC and cause an immediate desync).
pub fn find_gameplay_lua_scripts(mod_dir: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    let Ok(entries) = fs::read_dir(mod_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("modinfo"))
            .unwrap_or(false)
        {
            if let Ok(xml) = fs::read_to_string(&p) {
                extract_tag_files(&xml, "AddGameplayScripts", &mut out);
            }
        }
    }
    out
}

fn extract_tag_files(xml: &str, block_tag: &str, out: &mut HashSet<String>) {
    let open_pat = format!("<{}", block_tag);
    let close_pat = format!("</{}>", block_tag);
    let mut rest = xml;
    while let Some(start) = rest.find(&open_pat) {
        let after_open = &rest[start + open_pat.len()..];
        let Some(end) = after_open.find(&close_pat) else {
            break;
        };
        let block = &after_open[..end];
        let mut inner = block;
        while let Some(fs_idx) = inner.find("<File>") {
            let after_f = &inner[fs_idx + 6..];
            if let Some(fe_idx) = after_f.find("</File>") {
                let raw = after_f[..fe_idx].trim().replace('\\', "/").to_ascii_lowercase();
                if raw.ends_with(".lua") {
                    out.insert(raw);
                }
                inner = &after_f[fe_idx + 7..];
            } else {
                break;
            }
        }
        rest = &after_open[end + close_pat.len()..];
    }
}

/// Audits a mod's actual gameplay `.lua` scripts (registered in `.modinfo` `<AddGameplayScripts>`)
/// plus checks for `GetLocalPlayer():SetProperty()` in any script.
pub fn audit_mod_directory(mod_dir: &Path) -> ModAuditResult {
    let gameplay_set = find_gameplay_lua_scripts(mod_dir);
    let mut issues = Vec::new();
    let mut has_gameplay_math_random = false;
    let mut has_local_set_prop = false;

    scan_dir_recursive(
        mod_dir,
        mod_dir,
        &gameplay_set,
        &mut has_gameplay_math_random,
        &mut has_local_set_prop,
    );

    if has_gameplay_math_random {
        issues.push("Gameplay script uses non-deterministic math.random()".to_string());
    }
    if has_local_set_prop {
        issues.push("Writes synced state via GetLocalPlayer():SetProperty()".to_string());
    }

    let auto_patchable = has_gameplay_math_random && !has_local_set_prop;
    let patch_summary = if has_gameplay_math_random {
        Some("Auto-patched on sync: gameplay math.random() -> deterministic Game.GetRandNum()".to_string())
    } else {
        None
    };

    let mut gameplay_lua_paths: Vec<String> = gameplay_set.into_iter().collect();
    gameplay_lua_paths.sort();

    ModAuditResult {
        issues,
        auto_patchable,
        patch_summary,
        gameplay_lua_paths,
    }
}

fn scan_dir_recursive(
    root: &Path,
    cur: &Path,
    gameplay_set: &HashSet<String>,
    has_gameplay_math_random: &mut bool,
    has_local_set_prop: &mut bool,
) {
    let Ok(entries) = fs::read_dir(cur) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_dir_recursive(
                root,
                &path,
                gameplay_set,
                has_gameplay_math_random,
                has_local_set_prop,
            );
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("lua"))
            .unwrap_or(false)
        {
            let rel = path
                .strip_prefix(root)
                .ok()
                .map(|r| r.to_string_lossy().replace('\\', "/").to_ascii_lowercase())
                .unwrap_or_default();
            let is_gameplay = gameplay_set.contains(&rel);
            if let Ok(content) = fs::read_to_string(&path) {
                for line in content.lines() {
                    let trimmed = line.trim();
                    if trimmed.starts_with("--") {
                        continue;
                    }
                    if is_gameplay && trimmed.contains("math.random(") {
                        *has_gameplay_math_random = true;
                    }
                    if trimmed.contains("GetLocalPlayer()") && trimmed.contains(":SetProperty(") {
                        *has_local_set_prop = true;
                    }
                }
            }
        }
    }
}

/// Applies deterministic MP-safety patches ONLY to verified gameplay Lua scripts
/// (never touches FrontEnd/UI scripts or original Workshop files).
pub fn patch_lua_bytes_for_mp(rel_path: &str, input: &[u8], is_gameplay_script: bool) -> (Vec<u8>, bool) {
    if !is_gameplay_script || !rel_path.to_ascii_lowercase().ends_with(".lua") {
        return (input.to_vec(), false);
    }
    let Ok(text) = std::str::from_utf8(input) else {
        return (input.to_vec(), false);
    };
    if !text.contains("math.random(") {
        return (input.to_vec(), false);
    }

    // 1. Exact safe patch for RealStrategy.lua (forces Game.GetRandNum branch)
    let mut patched = text.replace(
        "if eOptionRand == 1 then return math.random(iMin, iMax); end",
        "-- [Civ6P2P MP-Safe Patch] Forced deterministic Game.GetRandNum instead of math.random",
    );

    // 2. Argument-aware deterministic PRNG shim for any remaining gameplay math.random() calls
    if patched.contains("math.random(") {
        let shim = concat!(
            "-- [Civ6P2P MP-Safe Patch] Argument-aware deterministic PRNG shim (gameplay context only)\n",
            "local function __civ6p2p_rand(a, b)\n",
            "    if Game and Game.GetRandNum then\n",
            "        if a ~= nil and b ~= nil then return Game.GetRandNum(b - a + 1, 'Civ6P2P') + a end\n",
            "        if a ~= nil then return Game.GetRandNum(a, 'Civ6P2P') + 1 end\n",
            "        return Game.GetRandNum(1000000, 'Civ6P2P') / 1000000.0\n",
            "    end\n",
            "    return math.random(a, b)\n",
            "end\n",
        );
        patched = format!("{}{}", shim, patched.replace("math.random(", "__civ6p2p_rand("));
    }

    let changed = patched != text;
    (patched.into_bytes(), changed)
}

/// Reads a host mod file and applies gameplay-only MP-safety patching when authorized by `.modinfo`.
pub fn read_file_with_mp_patch(
    full_path: &Path,
    rel_path: &str,
    gameplay_scripts: &HashSet<String>,
) -> Result<(Vec<u8>, String, bool)> {
    let raw = fs::read(full_path)?;
    let norm = rel_path.replace('\\', "/").to_ascii_lowercase();
    let is_gameplay = gameplay_scripts.contains(&norm);
    let (final_bytes, patched) = patch_lua_bytes_for_mp(rel_path, &raw, is_gameplay);
    let hash = blake3::hash(&final_bytes).to_hex().to_string();
    Ok((final_bytes, hash, patched))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_real_strategy_math_random_in_gameplay_context() {
        let src = b"function GetRandomNumber(iMin, iMax)\n\tif eOptionRand == 1 then return math.random(iMin, iMax); end\n\treturn Game.GetRandNum(iMax - iMin + 1) + iMin;\nend\n";
        let (out, changed) = patch_lua_bytes_for_mp("Lua/RealStrategy.lua", src, true);
        assert!(changed);
        let s = String::from_utf8(out).unwrap();
        assert!(!s.contains("math.random("));
        assert!(s.contains("Game.GetRandNum"));
    }

    #[test]
    fn skips_ui_scripts_to_avoid_rng_desync() {
        let src = b"local x = math.random(1, 10)\n";
        let (out, changed) = patch_lua_bytes_for_mp("Override/AdvancedSetup.lua", src, false);
        assert!(!changed);
        assert_eq!(out, src);
    }

    #[test]
    fn parses_modinfo_gameplay_scripts() {
        let xml = r#"<Mod><InGameActions><AddGameplayScripts id="RS"><File>Lua/RealStrategy.lua</File></AddGameplayScripts></InGameActions></Mod>"#;
        let mut set = HashSet::new();
        extract_tag_files(xml, "AddGameplayScripts", &mut set);
        assert!(set.contains("lua/realstrategy.lua"));
    }
}
