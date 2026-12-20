use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPrefs {
    pub display_name: String,
    pub civ6_exe_override: Option<String>,
    pub excluded_mod_ids: HashSet<String>,
    pub auto_dx11: bool,
    pub enable_net_logs: bool,
}

impl Default for UserPrefs {
    fn default() -> Self {
        let user = std::env::var("USERNAME").unwrap_or_else(|_| "Player".to_string());
        Self {
            display_name: user,
            civ6_exe_override: None,
            excluded_mod_ids: HashSet::new(),
            auto_dx11: true,
            enable_net_logs: true,
        }
    }
}

impl UserPrefs {
    pub fn path() -> PathBuf {
        let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(base).join("Civ6P2P").join("prefs.json")
    }

    pub fn load() -> Self {
        fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let p = Self::path();
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(p, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}
