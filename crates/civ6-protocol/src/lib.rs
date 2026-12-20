pub mod manifest;

use serde::{Deserialize, Serialize};

/// ALPN identifier for Civ 6 P2P QUIC sessions.
pub const CIV6_P2P_ALPN: &[u8] = b"civ6-p2p/1";

/// Civ 6 LAN discovery UDP port range (host listens on 62900, clients broadcast 62900..=62999).
pub const CIV6_LAN_DISCOVERY_PORT: u16 = 62900;
pub const CIV6_LAN_DISCOVERY_PORT_END: u16 = 62999;

/// Civ 6 LAN session traffic UDP port.
pub const CIV6_LAN_SESSION_PORT: u16 = 62056;

/// Control stream messages exchanged over reliable QUIC bidirectional streams.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ControlMessage {
    /// Client requests host session info and active mod manifest.
    Hello {
        client_name: String,
        protocol_version: u32,
        game_build_hash: Option<String>,
    },
    /// Host responds with session parameters and complete BLAKE3 mod manifest.
    Welcome {
        host_name: String,
        protocol_version: u32,
        game_build_hash: Option<String>,
        manifest: manifest::ModManifest,
    },
    /// Client requests specific missing or mismatched files by (mod_id, relative_path).
    RequestFiles {
        files: Vec<FileRequest>,
    },
    /// Host streams file data chunk.
    FileChunk {
        mod_id: String,
        rel_path: String,
        offset: u64,
        total_size: u64,
        blake3_hash: String,
        data: Vec<u8>,
    },
    /// Host signals all requested files have been transmitted.
    SyncComplete,
    /// Host broadcasts the live pre-game room roster to all connected peers.
    RosterUpdate {
        peers: Vec<PeerRosterEntry>,
    },
    /// Host triggers synchronized game launch for all peers in the room.
    LaunchGame {
        dx11_only: bool,
        auto_lobby: bool,
        nonce: String,
        game_tag: String,
    },
    /// Host signals its Civ 6 LAN Staging Room is live so friends auto-launch and auto-join.
    LobbyReady {
        nonce: String,
        game_tag: String,
    },
    /// Diagnostic OOS / AutoArchive mismatch report from either peer.
    OosReport {
        turn: Option<u32>,
        archive_name: String,
        host_hash: u32,
        remote_hash: u32,
    },
    /// Error message from peer.
    Error(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerRosterEntry {
    pub name: String,
    pub virtual_ip: String,
    pub synced: bool,
    pub is_host: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRequest {
    pub mod_id: String,
    pub rel_path: String,
}

/// Framed LAN UDP packet tunneled over P2P (QUIC datagram or stream).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TunneledUdpPacket {
    /// Logical destination port in Civ 6 (e.g., 62900 for discovery, 62056 for session).
    pub dst_port: u16,
    /// Original sender port (for routing replies back to the right local socket).
    pub src_port: u16,
    /// True if the original Civ 6 call was a broadcast (255.255.255.255 / subnet broadcast).
    pub is_broadcast: bool,
    /// Raw UDP payload bytes.
    pub payload: Vec<u8>,
}

/// Runtime config written by `civ6-p2p.exe` and read by `civ6_hook.dll` on attach.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookSessionConfig {
    /// "host" or "client"
    pub role: String,
    /// Local UDP port where `civ6-p2p.exe` listens for intercepted Civ 6 discovery packets (62900..62999).
    pub local_discovery_proxy_port: u16,
    /// Local UDP port where `civ6-p2p.exe` listens for intercepted Civ 6 session packets (62056).
    pub local_session_proxy_port: u16,
    /// Optional isolated Mods directory for this session.
    pub isolated_mods_dir: Option<String>,
    /// Enable FGameSyncManager hash fix + FPU determinism pin.
    pub enable_sync_fix: bool,
    /// Path to write hook & OOS diagnostic logs.
    pub log_path: String,
}

impl HookSessionConfig {
    pub fn default_config_path() -> std::path::PathBuf {
        let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
        std::path::PathBuf::from(base)
            .join("Civ6P2P")
            .join("session.json")
    }
}
