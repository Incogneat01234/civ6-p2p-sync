use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use civ6_protocol::{ControlMessage, TunneledUdpPacket, CIV6_P2P_ALPN};
use iroh::{Endpoint, NodeAddr};
use serde::{de::DeserializeOwned, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const JOIN_PREFIX: &str = "CIV6-";

/// Encodes an `iroh::NodeAddr` into a copy-pasteable Join Code.
pub fn encode_join_code(addr: &NodeAddr) -> Result<String> {
    let json = serde_json::to_vec(addr)?;
    Ok(format!("{}{}", JOIN_PREFIX, URL_SAFE_NO_PAD.encode(json)))
}

/// Decodes a Join Code back into an `iroh::NodeAddr`.
pub fn decode_join_code(code: &str) -> Result<NodeAddr> {
    let trimmed = code.trim();
    let payload = trimmed
        .strip_prefix(JOIN_PREFIX)
        .context("Join code must start with CIV6-")?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload)
        .context("Invalid base64 in join code")?;
    let addr: NodeAddr = serde_json::from_slice(&bytes).context("Invalid NodeAddr JSON")?;
    Ok(addr)
}

/// Creates a P2P QUIC endpoint with automatic NAT hole-punching and relay fallback.
pub async fn create_p2p_endpoint() -> Result<Endpoint> {
    let endpoint = Endpoint::builder()
        .alpns(vec![CIV6_P2P_ALPN.to_vec()])
        .discovery_n0()
        .bind()
        .await?;
    Ok(endpoint)
}

/// Length-prefixed JSON frame writer over a QUIC stream.
pub async fn send_frame<T: Serialize, W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    msg: &T,
) -> Result<()> {
    let bytes = serde_json::to_vec(msg)?;
    let len = bytes.len() as u32;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&bytes).await?;
    Ok(())
}

/// Length-prefixed JSON frame reader over a QUIC stream.
pub async fn recv_frame<T: DeserializeOwned, R: AsyncReadExt + Unpin>(
    reader: &mut R,
) -> Result<Option<T>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > 64 * 1024 * 1024 {
        bail!("Frame too large: {} bytes", len);
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    let msg: T = serde_json::from_slice(&buf)?;
    Ok(Some(msg))
}

pub async fn send_control(
    send: &mut iroh::endpoint::SendStream,
    msg: &ControlMessage,
) -> Result<()> {
    send_frame(send, msg).await
}

pub async fn recv_control(
    recv: &mut iroh::endpoint::RecvStream,
) -> Result<Option<ControlMessage>> {
    recv_frame(recv).await
}

/// Sends a tunneled Civ 6 LAN UDP packet via QUIC datagram (lowest latency),
/// automatically falling back to a unidirectional QUIC stream if payload exceeds MTU.
pub async fn send_udp_packet(
    conn: &iroh::endpoint::Connection,
    pkt: &TunneledUdpPacket,
) -> Result<()> {
    let bytes = serde_json::to_vec(pkt)?;
    let max_dgram = conn.max_datagram_size().unwrap_or(0);
    if max_dgram > 0 && bytes.len() <= max_dgram {
        conn.send_datagram(bytes.into())?;
    } else {
        let mut uni = conn.open_uni().await?;
        let len = bytes.len() as u32;
        uni.write_all(&len.to_be_bytes()).await?;
        uni.write_all(&bytes).await?;
        uni.finish()?;
    }
    Ok(())
}

/// Receives a tunneled Civ 6 LAN UDP packet from either QUIC datagrams or fallback uni streams.
pub async fn recv_udp_packet(
    conn: &iroh::endpoint::Connection,
) -> Result<TunneledUdpPacket> {
    tokio::select! {
        res = conn.read_datagram() => {
            let raw = res?;
            let pkt: TunneledUdpPacket = serde_json::from_slice(&raw)?;
            Ok(pkt)
        }
        res = conn.accept_uni() => {
            let mut uni = res?;
            let pkt = recv_frame::<TunneledUdpPacket, _>(&mut uni)
                .await?
                .context("Empty uni stream")?;
            Ok(pkt)
        }
    }
}
