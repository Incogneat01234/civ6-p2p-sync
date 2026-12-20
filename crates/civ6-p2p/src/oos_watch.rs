use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::Duration;
use tracing::{info, warn};

/// Locates Civ 6's `net_message_debug.log` in LocalAppData or Documents.
pub fn find_net_log() -> Option<PathBuf> {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local)
            .join("Firaxis Games")
            .join("Sid Meier's Civilization VI")
            .join("Logs")
            .join("net_message_debug.log");
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(profile)
            .join("Documents")
            .join("My Games")
            .join("Sid Meier's Civilization VI")
            .join("Logs")
            .join("net_message_debug.log");
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// Background watcher that tails `net_message_debug.log` and immediately reports
/// `AutoArchive out of sync` / hash mismatch lines.
pub async fn watch_oos_logs() {
    let Some(path) = find_net_log() else {
        info!("OOS watcher: net_message_debug.log not found yet (enable NetMessageLogs 1 in UserOptions.txt)");
        return;
    };
    info!("OOS watcher tailing {}", path.display());
    let mut offset = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);

    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len < offset {
            offset = 0;
        }
        if len == offset {
            continue;
        }
        let mut reader = BufReader::new(file);
        if reader.seek(SeekFrom::Start(offset)).is_err() {
            continue;
        }
        let mut line = String::new();
        while let Ok(n) = reader.read_line(&mut line) {
            if n == 0 {
                break;
            }
            offset += n as u64;
            if line.contains("out of sync")
                || line.contains("AutoArchive")
                || line.contains("Resync")
                || line.contains("Hash")
            {
                warn!("[OOS-DIAG] {}", line.trim_end());
            }
            line.clear();
        }
    }
}
