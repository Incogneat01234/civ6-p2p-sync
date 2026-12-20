use crate::p2p::{recv_udp_packet, send_udp_packet};
use anyhow::Result;
use civ6_protocol::{TunneledUdpPacket, CIV6_LAN_DISCOVERY_PORT, CIV6_LAN_SESSION_PORT};
use iroh::endpoint::Connection;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::UdpSocket;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

/// Host-side LAN bridge: receives tunneled UDP packets from a remote peer and injects them
/// into the host's local Civ 6 LAN ports (62900 discovery, 62056 session) using a unique
/// loopback IPv4 (`127.0.0.slot`, e.g., `127.0.0.2`, `127.0.0.3`...) so Civ 6's LAN engine
/// sees every remote friend as a distinct machine.
pub async fn run_host_lan_bridge(conn: Connection, peer_slot: u8) -> Result<()> {
    let bind_octet = peer_slot.clamp(2, 254);
    let bind_ip = format!("127.0.0.{}", bind_octet);
    let discovery_sock = Arc::new(UdpSocket::bind((bind_ip.as_str(), 0)).await?);
    let session_sock = Arc::new(UdpSocket::bind((bind_ip.as_str(), 0)).await?);
    info!(
        "Host LAN bridge bound unique virtual IP {} for peer {:?}",
        bind_ip,
        conn.remote_node_id()
    );

    let last_client_disc_port = Arc::new(Mutex::new(CIV6_LAN_DISCOVERY_PORT));
    let last_client_sess_port = Arc::new(Mutex::new(CIV6_LAN_SESSION_PORT));

    // Task 1: Forward local Civ 6 host discovery replies back to peer over QUIC
    let d_sock = discovery_sock.clone();
    let d_conn = conn.clone();
    let d_port = last_client_disc_port.clone();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65535];
        while let Ok((n, _from)) = d_sock.recv_from(&mut buf).await {
            let dst = *d_port.lock().await;
            let pkt = TunneledUdpPacket {
                dst_port: dst,
                src_port: CIV6_LAN_DISCOVERY_PORT,
                is_broadcast: false,
                payload: buf[..n].to_vec(),
            };
            if let Err(e) = send_udp_packet(&d_conn, &pkt).await {
                warn!("Host discovery reply tunnel error: {}", e);
                break;
            }
        }
    });

    // Task 2: Forward local Civ 6 host session replies back to peer over QUIC
    let s_sock = session_sock.clone();
    let s_conn = conn.clone();
    let s_port = last_client_sess_port.clone();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65535];
        while let Ok((n, _from)) = s_sock.recv_from(&mut buf).await {
            let dst = *s_port.lock().await;
            let pkt = TunneledUdpPacket {
                dst_port: dst,
                src_port: CIV6_LAN_SESSION_PORT,
                is_broadcast: false,
                payload: buf[..n].to_vec(),
            };
            if let Err(e) = send_udp_packet(&s_conn, &pkt).await {
                warn!("Host session reply tunnel error: {}", e);
                break;
            }
        }
    });

    // Main loop: Receive peer datagrams -> send to local Civ 6 host
    info!("Host LAN bridge active for peer {}", conn.remote_node_id()?);
    loop {
        match recv_udp_packet(&conn).await {
            Ok(pkt) => {
                if pkt.is_broadcast || pkt.dst_port >= CIV6_LAN_DISCOVERY_PORT {
                    *last_client_disc_port.lock().await = pkt.src_port;
                    let target: SocketAddr = ([127, 0, 0, 1], CIV6_LAN_DISCOVERY_PORT).into();
                    let _ = discovery_sock.send_to(&pkt.payload, target).await;
                    debug!("Host <- Peer discovery ({} bytes)", pkt.payload.len());
                } else {
                    *last_client_sess_port.lock().await = pkt.src_port;
                    let target: SocketAddr = ([127, 0, 0, 1], CIV6_LAN_SESSION_PORT).into();
                    let _ = session_sock.send_to(&pkt.payload, target).await;
                    debug!("Host <- Peer session ({} bytes)", pkt.payload.len());
                }
            }
            Err(e) => {
                info!("Peer LAN bridge closed: {}", e);
                break;
            }
        }
    }

    Ok(())
}

/// Client-side LAN bridge: listens on loopback proxy ports configured in `civ6_hook.dll`,
/// forwards Civ 6's discovery/session packets over QUIC to Host, and delivers Host replies back.
pub async fn run_client_lan_bridge(
    conn: Connection,
    discovery_proxy_port: u16,
    session_proxy_port: u16,
) -> Result<()> {
    let disc_sock = Arc::new(UdpSocket::bind(("127.0.0.1", discovery_proxy_port)).await?);
    let sess_sock = Arc::new(UdpSocket::bind(("127.0.0.1", session_proxy_port)).await?);
    info!(
        "Client LAN proxy listening on 127.0.0.1:{} (discovery) and 127.0.0.1:{} (session)",
        discovery_proxy_port, session_proxy_port
    );

    let civ_disc_addr: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
    let civ_sess_addr: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));

    // Task 1: Civ 6 client discovery -> Host over QUIC
    let ds = disc_sock.clone();
    let dc = conn.clone();
    let da = civ_disc_addr.clone();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65535];
        while let Ok((n, from)) = ds.recv_from(&mut buf).await {
            *da.lock().await = Some(from);
            let pkt = TunneledUdpPacket {
                dst_port: CIV6_LAN_DISCOVERY_PORT,
                src_port: from.port(),
                is_broadcast: true,
                payload: buf[..n].to_vec(),
            };
            if let Err(e) = send_udp_packet(&dc, &pkt).await {
                warn!("Client discovery send error: {}", e);
                break;
            }
        }
    });

    // Task 2: Civ 6 client session -> Host over QUIC
    let ss = sess_sock.clone();
    let sc = conn.clone();
    let sa = civ_sess_addr.clone();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65535];
        while let Ok((n, from)) = ss.recv_from(&mut buf).await {
            *sa.lock().await = Some(from);
            let pkt = TunneledUdpPacket {
                dst_port: CIV6_LAN_SESSION_PORT,
                src_port: from.port(),
                is_broadcast: false,
                payload: buf[..n].to_vec(),
            };
            if let Err(e) = send_udp_packet(&sc, &pkt).await {
                warn!("Client session send error: {}", e);
                break;
            }
        }
    });

    // Main loop: Host replies over QUIC -> local Civ 6 socket
    loop {
        match recv_udp_packet(&conn).await {
            Ok(pkt) => {
                if pkt.src_port == CIV6_LAN_DISCOVERY_PORT {
                    if let Some(addr) = *civ_disc_addr.lock().await {
                        let _ = disc_sock.send_to(&pkt.payload, addr).await;
                    }
                } else if let Some(addr) = *civ_sess_addr.lock().await {
                    let _ = sess_sock.send_to(&pkt.payload, addr).await;
                }
            }
            Err(e) => {
                info!("Client P2P connection closed: {}", e);
                break;
            }
        }
    }

    Ok(())
}
