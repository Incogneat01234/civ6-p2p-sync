#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod embedded_mod;
mod lan_bridge;
mod launcher;
mod mods;
mod oos_watch;
mod p2p;
mod patcher;
mod prefs;
mod reporter;
mod tuner;
mod ui;
mod updater;

use anyhow::{bail, Context, Result};
use civ6_protocol::{ControlMessage, HookSessionConfig};
use clap::{Parser, Subcommand};
use std::io::{self, Read, Write};
use std::sync::Arc;
use tracing::{error, info, warn};

const PROTOCOL_VERSION: u32 = 1;
const CHUNK_SIZE: usize = 256 * 1024; // 256 KB per chunk

#[derive(Parser)]
#[command(name = "civ6-p2p", about = "Civ 6 P2P LAN Tunnel + Host Mod Auto-Sync + OOS Fix")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Inspect active non-DLC Civ 6 mods from Mods.sqlite and compute BLAKE3 manifest.
    InspectMods {
        /// Include disabled mods as well as enabled ones.
        #[arg(long)]
        all: bool,
    },
    /// Host a P2P Civ 6 session: serves mod auto-sync + LAN tunnel + Join Code.
    Host {
        /// Display name shown to joining friends.
        #[arg(long, default_value = "Host")]
        name: String,
        /// Inject civ6_hook.dll into a currently running Civ 6 process.
        #[arg(long)]
        attach: bool,
    },
    /// Join a friend's P2P Civ 6 session using their CIV6-... Join Code.
    Join {
        /// Join code printed by the host.
        code: String,
        /// Display name.
        #[arg(long, default_value = "Player")]
        name: String,
        /// Skip interactive confirmation before downloading host mods.
        #[arg(long)]
        auto_accept: bool,
        /// Inject civ6_hook.dll into a currently running Civ 6 process.
        #[arg(long)]
        attach: bool,
    },
    /// Attach civ6_hook.dll directly to a running Civ 6 process (for testing).
    Attach {
        #[arg(long, default_value = "host")]
        role: String,
    },
    /// Remove previously staged Civ6P2P_Synced mods from Civ 6's Documents\Mods folder.
    CleanStaged,
    /// Check GitHub Releases for a newer version of Civ6P2P.exe.
    CheckUpdate,
    /// Run the UI HTTP server headlessly on a specific port (for browser preview / testing).
    ServeUi {
        #[arg(long, default_value_t = 17654)]
        port: u16,
    },
}

#[cfg(windows)]
fn attach_parent_console_if_cli() {
    if std::env::args_os().len() > 1 {
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(
                windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
            );
        }
    }
}

fn main() -> Result<()> {
    #[cfg(windows)]
    attach_parent_console_if_cli();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "civ6_p2p=info".into()),
        )
        .init();

    let cli = Cli::parse();
    if cli.command.is_none() {
        return ui::run_native_launcher();
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async_main(cli.command.unwrap()))
}

async fn async_main(command: Commands) -> Result<()> {
    match command {
        Commands::InspectMods { all } => cmd_inspect_mods(!all),
        Commands::Host { name, attach } => cmd_host(name, attach).await,
        Commands::Join {
            code,
            name,
            auto_accept,
            attach,
        } => cmd_join(code, name, auto_accept, attach).await,
        Commands::Attach { role } => cmd_attach(role),
        Commands::CleanStaged => {
            if mods::clean_staged_mods()? {
                println!("Removed Civ6P2P_Synced staged mods cleanly.");
            } else {
                println!("No staged mods found.");
            }
            Ok(())
        }
        Commands::CheckUpdate => {
            let info = updater::check_for_update().await?;
            println!(
                "Repo: {} | Current: v{} | Latest: v{} | Update available: {}",
                info.repo, info.current_version, info.latest_version, info.update_available
            );
            Ok(())
        }
        Commands::ServeUi { port } => ui::run_headless_server(port).await,
    }
}

fn cmd_inspect_mods(only_enabled: bool) -> Result<()> {
    let catalog = mods::build_host_mod_catalog(only_enabled)?;
    println!(
        "Active non-DLC mods: {} | Total size: {:.2} MB | Manifest BLAKE3: {}",
        catalog.manifest.mods.len(),
        catalog.manifest.total_bytes as f64 / (1024.0 * 1024.0),
        &catalog.manifest.manifest_hash[..16]
    );
    for m in &catalog.manifest.mods {
        let bytes: u64 = m.files.iter().map(|f| f.size).sum();
        println!(
            "  - {} (v{}, {} files, {:.1} KB) [{}]",
            m.name,
            m.version,
            m.files.len(),
            bytes as f64 / 1024.0,
            m.mod_id
        );
    }
    let risks = catalog.manifest.audit_known_desync_risks();
    if !risks.is_empty() {
        println!("\n[DESYNC AUDIT WARNINGS]");
        for (mod_name, reason) in risks {
            println!("  ! {}: {}", mod_name, reason);
        }
    }
    Ok(())
}

fn cmd_attach(role: String) -> Result<()> {
    let Some((pid, exe_name)) = launcher::find_running_civ6_pid()? else {
        bail!("No running CivilizationVI.exe / CivilizationVI_DX12.exe process found");
    };
    let log_path = HookSessionConfig::default_config_path()
        .parent()
        .unwrap()
        .join("hook.log")
        .to_string_lossy()
        .into_owned();
    let cfg = HookSessionConfig {
        role,
        local_discovery_proxy_port: 62910,
        local_session_proxy_port: 62057,
        isolated_mods_dir: None,
        enable_sync_fix: true,
        log_path: log_path.clone(),
    };
    let cfg_path = launcher::write_hook_config(&cfg)?;
    let dll = launcher::find_hook_dll()?;
    launcher::inject_hook_dll(pid, &dll)?;
    println!(
        "Injected {} into {} (PID {}). Config: {} | Log: {}",
        dll.display(),
        exe_name,
        pid,
        cfg_path.display(),
        log_path
    );
    Ok(())
}

async fn cmd_host(host_name: String, attach: bool) -> Result<()> {
    info!("Scanning host Mods.sqlite for active mods...");
    let catalog = Arc::new(mods::build_host_mod_catalog(true)?);
    info!(
        "Host manifest ready: {} mods, {:.2} MB (hash {})",
        catalog.manifest.mods.len(),
        catalog.manifest.total_bytes as f64 / (1024.0 * 1024.0),
        &catalog.manifest.manifest_hash[..16]
    );

    let risks = catalog.manifest.audit_known_desync_risks();
    for (mod_name, reason) in &risks {
        warn!("[DESYNC AUDIT] {}: {}", mod_name, reason);
    }

    if attach {
        cmd_attach("host".to_string())?;
    }

    tokio::spawn(oos_watch::watch_oos_logs());

    let endpoint = p2p::create_p2p_endpoint().await?;
    // Give iroh a brief moment to populate relay / direct addresses.
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    let node_addr = endpoint.node_addr().await?;
    let join_code = p2p::encode_join_code(&node_addr)?;

    println!("\n========================================================");
    println!("  CIV 6 P2P HOST READY");
    println!("  Share this Join Code with friends:");
    println!("  {}", join_code);
    println!("========================================================\n");
    println!("In Civ 6: Multiplayer -> Local Network -> Create Game.");

    while let Some(incoming) = endpoint.accept().await {
        let cat = catalog.clone();
        let hname = host_name.clone();
        tokio::spawn(async move {
            match incoming.await {
                Ok(conn) => {
                    info!("Peer connected: {:?}", conn.remote_node_id());
                    if let Err(e) = handle_host_peer(conn, cat, hname).await {
                        warn!("Peer session ended: {}", e);
                    }
                }
                Err(e) => warn!("Incoming connection failed: {}", e),
            }
        });
    }

    Ok(())
}

async fn handle_host_peer(
    conn: iroh::endpoint::Connection,
    catalog: Arc<mods::HostModCatalog>,
    host_name: String,
) -> Result<()> {
    // 1. Control stream: Hello -> Welcome(manifest) -> RequestFiles -> FileChunk* -> SyncComplete
    let (mut send, mut recv) = conn.accept_bi().await?;
    if let Some(ControlMessage::Hello {
        client_name,
        protocol_version,
        ..
    }) = p2p::recv_control(&mut recv).await?
    {
        info!("Peer '{}' connected (proto v{})", client_name, protocol_version);
        p2p::send_control(
            &mut send,
            &ControlMessage::Welcome {
                host_name,
                protocol_version: PROTOCOL_VERSION,
                game_build_hash: None,
                manifest: catalog.manifest.clone(),
            },
        )
        .await?;
    } else {
        bail!("Expected Hello on control stream");
    }

    if let Some(ControlMessage::RequestFiles { files }) = p2p::recv_control(&mut recv).await? {
        info!("Serving {} missing mod files to peer...", files.len());
        for req in files {
            let Some(root) = catalog.mod_roots.get(&req.mod_id) else {
                continue;
            };
            let safe_rel = civ6_protocol::manifest::validate_safe_rel_path(&req.rel_path)?;
            let full_path = root.join(safe_rel);
            let (total_size, hash) = civ6_protocol::manifest::hash_file(&full_path)?;
            let mut f = std::fs::File::open(&full_path)?;
            let mut offset = 0u64;
            let mut buf = vec![0u8; CHUNK_SIZE];
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 && total_size > 0 {
                    break;
                }
                p2p::send_control(
                    &mut send,
                    &ControlMessage::FileChunk {
                        mod_id: req.mod_id.clone(),
                        rel_path: req.rel_path.clone(),
                        offset,
                        total_size,
                        blake3_hash: hash.clone(),
                        data: buf[..n].to_vec(),
                    },
                )
                .await?;
                offset += n as u64;
                if offset >= total_size {
                    break;
                }
            }
        }
        p2p::send_control(&mut send, &ControlMessage::SyncComplete).await?;
        info!("Mod sync complete for peer; starting LAN UDP bridge");
    }

    // 2. Run live LAN UDP relay over QUIC datagrams (unique virtual IP slot 2)
    lan_bridge::run_host_lan_bridge(conn, 2).await
}

async fn cmd_join(
    code: String,
    client_name: String,
    auto_accept: bool,
    attach: bool,
) -> Result<()> {
    let host_addr = p2p::decode_join_code(&code)?;
    let endpoint = p2p::create_p2p_endpoint().await?;
    info!("Connecting P2P to host {}...", host_addr.node_id);
    let conn = endpoint
        .connect(host_addr, civ6_protocol::CIV6_P2P_ALPN)
        .await
        .context("Failed to connect P2P to host")?;
    info!("Connected to host!");

    let (mut send, mut recv) = conn.open_bi().await?;
    p2p::send_control(
        &mut send,
        &ControlMessage::Hello {
            client_name,
            protocol_version: PROTOCOL_VERSION,
            game_build_hash: None,
        },
    )
    .await?;

    let manifest = match p2p::recv_control(&mut recv).await? {
        Some(ControlMessage::Welcome {
            host_name,
            manifest,
            ..
        }) => {
            println!(
                "Host '{}' runs {} mods ({:.2} MB total, hash {})",
                host_name,
                manifest.mods.len(),
                manifest.total_bytes as f64 / (1024.0 * 1024.0),
                &manifest.manifest_hash[..16]
            );
            manifest
        }
        other => bail!("Unexpected response from host: {:?}", other),
    };

    let sync_dir = mods::client_sync_mods_dir();
    std::fs::create_dir_all(&sync_dir)?;
    let (missing, missing_bytes) = mods::compute_missing_files(&manifest, &sync_dir)?;

    if !missing.is_empty() {
        println!(
            "Delta-sync needed: {} files ({:.2} MB) -> {}",
            missing.len(),
            missing_bytes as f64 / (1024.0 * 1024.0),
            sync_dir.display()
        );
        if !auto_accept {
            print!("Download and sync these mods from host? [y/N]: ");
            io::stdout().flush()?;
            let mut ans = String::new();
            io::stdin().read_line(&mut ans)?;
            if !ans.trim().eq_ignore_ascii_case("y") {
                bail!("Mod sync declined by user");
            }
        }
    } else {
        println!("All host mods already synced and hash-verified!");
    }

    p2p::send_control(&mut send, &ControlMessage::RequestFiles { files: missing }).await?;

    while let Some(msg) = p2p::recv_control(&mut recv).await? {
        match msg {
            ControlMessage::FileChunk {
                mod_id,
                rel_path,
                offset,
                data,
                ..
            } => {
                mods::write_synced_chunk(&sync_dir, &mod_id, &rel_path, offset, &data)?;
            }
            ControlMessage::SyncComplete => {
                info!("All host mods synced and verified!");
                if !manifest.mods.is_empty() {
                    let staged = mods::stage_synced_mods_for_civ6(&manifest, &sync_dir)?;
                    println!("Staged {} host mods into {}", manifest.mods.len(), staged.display());
                }
                break;
            }
            ControlMessage::Error(e) => {
                error!("Host error: {}", e);
                bail!(e);
            }
            _ => {}
        }
    }

    if attach {
        cmd_attach("client".to_string())?;
    }

    tokio::spawn(oos_watch::watch_oos_logs());
    println!("P2P LAN tunnel active. In Civ 6: Multiplayer -> Local Network -> Host lobby appears.");
    lan_bridge::run_client_lan_bridge(conn, 62910, 62057).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use civ6_protocol::manifest::scan_mod_dir;
    use civ6_protocol::{TunneledUdpPacket, CIV6_LAN_DISCOVERY_PORT, CIV6_LAN_SESSION_PORT};
    use std::collections::HashMap;

    #[tokio::test]
    async fn e2e_p2p_mod_delta_sync_and_udp_tunnel() -> Result<()> {
        // 1. Create a temporary host mod directory with safe files + one forbidden .exe (must be skipped)
        let tmp = std::env::temp_dir().join(format!("civ6_p2p_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let host_mod_dir = tmp.join("host_mod");
        let client_cache = tmp.join("client_cache");
        std::fs::create_dir_all(host_mod_dir.join("scripts"))?;
        std::fs::create_dir_all(&client_cache)?;
        std::fs::write(host_mod_dir.join("test.modinfo"), "<Mod id=\"test-mod-1\"/>")?;
        std::fs::write(host_mod_dir.join("scripts/rules.lua"), "print('deterministic')\n")?;
        std::fs::write(host_mod_dir.join("blocked.exe"), b"MZ_SHOULD_NOT_SYNC")?;

        let entry = scan_mod_dir(
            "test-mod-1".into(),
            "Test Mod".into(),
            "1".into(),
            &host_mod_dir,
        )?;
        assert_eq!(entry.files.len(), 2, "blocked.exe must be excluded from host manifest");

        let manifest = civ6_protocol::manifest::ModManifest::from_entries(vec![entry]);
        let mut mod_roots = HashMap::new();
        mod_roots.insert("test-mod-1".to_string(), host_mod_dir.clone());
        let catalog = Arc::new(mods::HostModCatalog {
            manifest: manifest.clone(),
            mod_roots,
        });

        // 2. Spin up two real iroh P2P endpoints and connect via CIV6-... Join Code
        let host_ep = p2p::create_p2p_endpoint().await?;
        let client_ep = p2p::create_p2p_endpoint().await?;
        let host_addr = host_ep.node_addr().await?;
        let join_code = p2p::encode_join_code(&host_addr)?;
        let decoded = p2p::decode_join_code(&join_code)?;
        assert_eq!(decoded.node_id, host_addr.node_id);

        let cat_clone = catalog.clone();
        let host_task = tokio::spawn(async move {
            let incoming = host_ep.accept().await.expect("incoming");
            let conn = incoming.await.expect("conn");
            let (mut send, mut recv) = conn.accept_bi().await.expect("accept_bi");
            let _hello = p2p::recv_control(&mut recv).await.unwrap();
            p2p::send_control(
                &mut send,
                &ControlMessage::Welcome {
                    host_name: "TestHost".into(),
                    protocol_version: PROTOCOL_VERSION,
                    game_build_hash: None,
                    manifest: cat_clone.manifest.clone(),
                },
            )
            .await
            .unwrap();
            if let Some(ControlMessage::RequestFiles { files }) =
                p2p::recv_control(&mut recv).await.unwrap()
            {
                for req in files {
                    let root = cat_clone.mod_roots.get(&req.mod_id).unwrap();
                    let full = root.join(&req.rel_path);
                    let (sz, hash) = civ6_protocol::manifest::hash_file(&full).unwrap();
                    let data = std::fs::read(&full).unwrap();
                    p2p::send_control(
                        &mut send,
                        &ControlMessage::FileChunk {
                            mod_id: req.mod_id,
                            rel_path: req.rel_path,
                            offset: 0,
                            total_size: sz,
                            blake3_hash: hash,
                            data,
                        },
                    )
                    .await
                    .unwrap();
                }
                p2p::send_control(&mut send, &ControlMessage::SyncComplete)
                    .await
                    .unwrap();
            }

            // Echo two tunneled UDP packets (one small datagram, one 4KB MTU-fallback stream)
            for _ in 0..2 {
                let pkt = p2p::recv_udp_packet(&conn).await.unwrap();
                p2p::send_udp_packet(&conn, &pkt).await.unwrap();
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        });

        // 3. Client connects, delta-syncs, verifies BLAKE3 hashes, then tests UDP tunnel
        let conn = client_ep
            .connect(decoded, civ6_protocol::CIV6_P2P_ALPN)
            .await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        p2p::send_control(
            &mut send,
            &ControlMessage::Hello {
                client_name: "TestClient".into(),
                protocol_version: PROTOCOL_VERSION,
                game_build_hash: None,
            },
        )
        .await?;

        let host_manifest = match p2p::recv_control(&mut recv).await? {
            Some(ControlMessage::Welcome { manifest, .. }) => manifest,
            other => bail!("unexpected: {:?}", other),
        };
        let (missing, _) = mods::compute_missing_files(&host_manifest, &client_cache)?;
        assert_eq!(missing.len(), 2);

        p2p::send_control(&mut send, &ControlMessage::RequestFiles { files: missing }).await?;
        while let Some(msg) = p2p::recv_control(&mut recv).await? {
            match msg {
                ControlMessage::FileChunk {
                    mod_id,
                    rel_path,
                    offset,
                    data,
                    ..
                } => {
                    mods::write_synced_chunk(&client_cache, &mod_id, &rel_path, offset, &data)?;
                }
                ControlMessage::SyncComplete => break,
                _ => {}
            }
        }

        // Second delta check must show 0 missing files!
        let (missing_after, bytes_after) =
            mods::compute_missing_files(&host_manifest, &client_cache)?;
        assert!(missing_after.is_empty());
        assert_eq!(bytes_after, 0);
        assert!(!client_cache.join("test-mod-1/blocked.exe").exists());

        // 4. Test small discovery datagram (UDP 62900) + oversized 4KB session packet (UDP 62056)
        let disc_pkt = TunneledUdpPacket {
            dst_port: CIV6_LAN_DISCOVERY_PORT,
            src_port: 55123,
            is_broadcast: true,
            payload: br#"{"game":"Civ6","host":"Test"}"#.to_vec(),
        };
        p2p::send_udp_packet(&conn, &disc_pkt).await?;
        let disc_echo = p2p::recv_udp_packet(&conn).await?;
        assert_eq!(disc_echo.payload, disc_pkt.payload);

        let big_pkt = TunneledUdpPacket {
            dst_port: CIV6_LAN_SESSION_PORT,
            src_port: 55124,
            is_broadcast: false,
            payload: vec![0xAB; 4096],
        };
        p2p::send_udp_packet(&conn, &big_pkt).await?;
        let big_echo = p2p::recv_udp_packet(&conn).await?;
        assert_eq!(big_echo.payload.len(), 4096);
        assert_eq!(big_echo.payload, big_pkt.payload);

        host_task.await?;
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(())
    }
}
