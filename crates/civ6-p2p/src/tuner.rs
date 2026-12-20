use anyhow::{bail, Context, Result};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TUNER_ADDR: &str = "127.0.0.1:4318";
const MSG_TYPE_COMMAND: u32 = 3;

/// Ensures `EnableTuner 1` and `PlayIntroVideo 0` (skips opening movie!) are set in
/// `%LOCALAPPDATA%\Firaxis Games\Sid Meier's Civilization VI\AppOptions.txt`.
pub fn ensure_tuner_enabled() -> Result<bool> {
    let local = std::env::var("LOCALAPPDATA").context("LOCALAPPDATA not set")?;
    let path = PathBuf::from(local)
        .join("Firaxis Games")
        .join("Sid Meier's Civilization VI")
        .join("AppOptions.txt");
    if !path.exists() {
        return Ok(false);
    }
    let text = fs::read_to_string(&path)?;
    let mut updated = text.clone();
    if updated.contains("EnableTuner 0") {
        updated = updated.replace("EnableTuner 0", "EnableTuner 1");
    }
    if updated.contains("PlayIntroVideo 1") {
        updated = updated.replace("PlayIntroVideo 1", "PlayIntroVideo 0");
    }
    if updated != text {
        fs::write(&path, updated)?;
        return Ok(true);
    }
    Ok(false)
}

/// Sends a single framed FireTuner packet: `[4B payload_len LE][4B msg_type LE][payload + \0]`.
async fn send_packet(stream: &mut TcpStream, msg_type: u32, payload: &str) -> Result<()> {
    let mut body = payload.as_bytes().to_vec();
    body.push(0);
    let len = body.len() as u32;
    stream.write_all(&len.to_le_bytes()).await?;
    stream.write_all(&msg_type.to_le_bytes()).await?;
    stream.write_all(&body).await?;
    stream.flush().await?;
    Ok(())
}

/// Reads a single framed FireTuner response packet with timeout.
async fn recv_packet(stream: &mut TcpStream, timeout_ms: u64) -> Result<Option<(u32, String)>> {
    let mut hdr = [0u8; 8];
    match tokio::time::timeout(Duration::from_millis(timeout_ms), stream.read_exact(&mut hdr)).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Ok(Err(e)) => return Err(e.into()),
        Err(_) => return Ok(None),
    }
    let len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
    let msg_type = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    if len == 0 || len > 4 * 1024 * 1024 {
        return Ok(Some((msg_type, String::new())));
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).await?;
    let clean = String::from_utf8_lossy(&buf)
        .replace('\0', " ")
        .trim()
        .to_string();
    Ok(Some((msg_type, clean)))
}

/// Connects to Civ 6's FireTuner TCP port (`127.0.0.1:4318`) with retries while the game boots.
async fn connect_with_retry(max_wait_secs: u64) -> Result<TcpStream> {
    let deadline = std::time::Instant::now() + Duration::from_secs(max_wait_secs);
    loop {
        match TcpStream::connect(TUNER_ADDR).await {
            Ok(s) => return Ok(s),
            Err(e) => {
                if std::time::Instant::now() >= deadline {
                    bail!(
                        "Could not connect to Civ 6 FireTuner at {} ({}). Restart Civ 6 once so EnableTuner 1 takes effect.",
                        TUNER_ADDR,
                        e
                    );
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
}

/// Executes a Lua snippet inside the specified FireTuner Lua state index and reads output
/// until the `type=3` terminator packet arrives.
pub async fn exec_in_state(stream: &mut TcpStream, state_idx: u32, lua_code: &str) -> Result<String> {
    let cmd = format!("CMD:{}:{}", state_idx, lua_code);
    send_packet(stream, MSG_TYPE_COMMAND, &cmd).await?;
    let mut out = String::new();
    for _ in 0..8 {
        match recv_packet(stream, 400).await? {
            Some((3, ref s)) if s.is_empty() => break,
            Some((_, s)) if !s.is_empty() => {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&s);
            }
            Some(_) => {}
            None => break,
        }
    }
    Ok(out)
}

/// Dynamically probes active FrontEnd Lua states (`0..48`) to locate a context by `ContextPtr:GetID()`.
async fn find_context_state(stream: &mut TcpStream, target_ctx: &str) -> Result<Option<u32>> {
    let needle = format!("CTX={}", target_ctx);
    for idx in 0..48u32 {
        let resp = exec_in_state(
            stream,
            idx,
            "print('CTX=' .. tostring(ContextPtr and ContextPtr:GetID() or 'NONE'))",
        )
        .await?;
        if resp.contains("Invalid Lua State") || resp.contains("Bad lua state") {
            break;
        }
        if resp.contains(&needle) {
            return Ok(Some(idx));
        }
    }
    Ok(None)
}

/// Connects to FireTuner TCP 4318 and polls until the target FrontEnd Lua state (`HostGame` or `Lobby`)
/// has finished initializing after Civ 6's boot loading screen (up to `max_wait_secs`).
async fn wait_for_context_state(target_ctx: &str, max_wait_secs: u64) -> Result<(TcpStream, u32)> {
    let deadline = std::time::Instant::now() + Duration::from_secs(max_wait_secs);
    let mut stream = connect_with_retry(max_wait_secs).await?;

    loop {
        if let Ok(Some(idx)) = find_context_state(&mut stream, target_ctx).await {
            // Brief settle so MainMenu UI finishes its initial frame before popping HostGame/Lobby
            tokio::time::sleep(Duration::from_millis(600)).await;
            return Ok((stream, idx));
        }
        if std::time::Instant::now() >= deadline {
            bail!(
                "Timed out waiting for Civ 6 '{}' Lua state after {}s",
                target_ctx,
                max_wait_secs
            );
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        // Reconnect cleanly if Civ 6 reset the tuner socket during startup
        if stream.peer_addr().is_err() {
            stream = connect_with_retry(15).await?;
        }
    }
}

/// Connects to Civ 6 via FireTuner TCP 4318, waits until the `HostGame` Lua state finishes booting,
/// and automatically pops the stock LAN Host Game Setup screen with `GAME_NAME = game_tag` pre-filled.
pub async fn open_lan_host_screen(game_tag: &str) -> Result<String> {
    let (mut stream, host_idx) = wait_for_context_state("HostGame", 90).await?;

    let lua = format!(
        concat!(
            "GameConfiguration.SetToDefaults(GameModeTypes.LAN); ",
            "LuaEvents.ChangeMPLobbyMode('STANDARD_LAN'); ",
            "GameConfiguration.SetValue('GAME_NAME', '{}'); ",
            "UIManager:QueuePopup(ContextPtr, PopupPriority.Current); ",
            "print('HOSTGAME_POPPED');"
        ),
        game_tag
    );

    let out = exec_in_state(&mut stream, host_idx, &lua).await?;
    Ok(format!(
        "Opened Civ 6 LAN Host Game screen (state {}, tag '{}'): {}",
        host_idx,
        game_tag,
        out.replace('\n', " | ")
    ))
}

/// Connects to Civ 6 via FireTuner TCP 4318, waits until the `Lobby` Lua state finishes booting,
/// opens the Local Network browser, refreshes, and auto-joins the Host room matching `game_tag`.
pub async fn auto_join_lan_lobby(game_tag: &str) -> Result<String> {
    let (mut stream, lobby_idx) = wait_for_context_state("Lobby", 90).await?;

    let open_lua = concat!(
        "GameConfiguration.SetToDefaults(GameModeTypes.LAN); ",
        "LuaEvents.ChangeMPLobbyMode('STANDARD_LAN'); ",
        "UIManager:QueuePopup(ContextPtr, PopupPriority.Current);"
    );
    let _ = exec_in_state(&mut stream, lobby_idx, open_lua).await;
    tokio::time::sleep(Duration::from_millis(800)).await;

    let join_lua = format!(
        concat!(
            "Matchmaking.InitLobby(LobbyTypes.LOBBY_LAN); ",
            "Matchmaking.RefreshGameList(); ",
            "local list = Matchmaking.GetGameList() or {{}}; ",
            "for _, g in ipairs(list) do ",
            "  if g.serverName == '{}' or '{}' == '' then ",
            "    Network.JoinGame(g.serverID); ",
            "    print('AUTO_JOINED:' .. tostring(g.serverName)); ",
            "    return; ",
            "  end ",
            "end"
        ),
        game_tag, game_tag
    );

    for _ in 0..12 {
        let out = exec_in_state(&mut stream, lobby_idx, &join_lua).await?;
        if out.contains("AUTO_JOINED:") {
            return Ok(format!(
                "Auto-joined Host lobby '{}' via FireTuner (state {})!",
                game_tag, lobby_idx
            ));
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    Ok(format!(
        "Opened Local Network lobby browser (state {}); click '{}' to join.",
        lobby_idx, game_tag
    ))
}
