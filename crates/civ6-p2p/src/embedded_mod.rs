use anyhow::{Context, Result};
use std::fs;
use std::path::PathBuf;

const MODINFO: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Mod id="c6p2p001-77a1-4b2e-9c11-000000000001" version="1">
  <Properties>
    <Name>Civ 6 P2P AutoLobby Helper</Name>
    <Description>Read-only UI helper for Civ 6 P2P Launcher. Logs LAN lobby status without mutating GameCore state.</Description>
    <Authors>Civ6P2P</Authors>
    <CompatibleVersions>1.2,2.0</CompatibleVersions>
  </Properties>
  <FrontEndActions>
    <ImportFiles id="Civ6P2P_FrontEnd">
      <File>UI/Civ6P2P_Status.lua</File>
    </ImportFiles>
  </FrontEndActions>
  <Files>
    <File>UI/Civ6P2P_Status.lua</File>
  </Files>
</Mod>
"#;

const STATUS_LUA: &str = r#"-- Civ 6 P2P Read-Only UI Helper (Zero GameCore mutation, 100% MP deterministic)
print("[Civ6P2P] AutoLobby UI Helper loaded. Use Multiplayer -> Local Network to connect via P2P tunnel.");
"#;

/// Stages the tiny bundled read-only UI helper mod into Civ 6's Documents\Mods folder.
pub fn ensure_autolobby_mod_staged() -> Result<PathBuf> {
    let root = crate::mods::resolve_documents_dir()?
        .join("My Games")
        .join("Sid Meier's Civilization VI")
        .join("Mods")
        .join("Civ6P2P_AutoLobby");
    let ui_dir = root.join("UI");
    fs::create_dir_all(&ui_dir)?;
    fs::write(root.join("Civ6P2P_AutoLobby.modinfo"), MODINFO)?;
    fs::write(ui_dir.join("Civ6P2P_Status.lua"), STATUS_LUA)?;
    Ok(root)
}

/// Ensures `NetMessageLogs 1` is enabled in Civ 6's `UserOptions.txt` for live OOS diagnostics.
pub fn ensure_net_logging_enabled() -> Result<()> {
    let local = std::env::var("LOCALAPPDATA").context("LOCALAPPDATA not set")?;
    let path = PathBuf::from(local)
        .join("Firaxis Games")
        .join("Sid Meier's Civilization VI")
        .join("UserOptions.txt");
    if !path.exists() {
        return Ok(());
    }
    let text = fs::read_to_string(&path)?;
    if text.contains("NetMessageLogs 0") {
        let updated = text.replace("NetMessageLogs 0", "NetMessageLogs 1");
        fs::write(&path, updated)?;
    }
    Ok(())
}
