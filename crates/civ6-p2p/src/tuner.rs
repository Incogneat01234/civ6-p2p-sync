use anyhow::{bail, Context, Result};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TUNER_ADDR: &str = "127.0.0.1:4318";
const MSG_TYPE_COMMAND: u32 = 3;

/// Ensures `EnableTuner 1` and `PlayIntroVideo 0` (skips opening movie) are set in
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

async fn drain_unsolicited(stream: &mut TcpStream) {
    for _ in 0..32 {
        match recv_packet(stream, 40).await {
            Ok(Some(_)) => {}
            _ => break,
        }
    }
}

/// Executes a single Lua command in `state_idx`, reading until Civ 6's `type=3` terminator.
pub async fn exec_in_state(stream: &mut TcpStream, state_idx: u32, lua_code: &str) -> Result<String> {
    drain_unsolicited(stream).await;
    let cmd = format!("CMD:{}:{}", state_idx, lua_code);
    send_packet(stream, MSG_TYPE_COMMAND, &cmd).await?;
    let mut out = String::new();
    for _ in 0..16 {
        match recv_packet(stream, 500).await? {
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

/// Checks likely indices first (1 packet = ~2ms, zero stutter) before scanning 0..36.
async fn probe_target_once(stream: &mut TcpStream, target_ctx: &str, hot_indices: &[u32]) -> Result<Option<u32>> {
    let needle = format!("CTX={}", target_ctx);
    let probe_lua = "print('CTX=' .. tostring(ContextPtr and ContextPtr:GetID() or 'NONE'))";

    // Fast path: check known stock indices first (prevents 48-state stutter!)
    for &idx in hot_indices {
        let resp = exec_in_state(stream, idx, probe_lua).await?;
        if resp.contains(&needle) {
            return Ok(Some(idx));
        }
    }

    // Fallback scan only if Civ 6 has finished creating states (state 0 responds)
    let s0 = exec_in_state(stream, 0, probe_lua).await?;
    if s0.contains("Invalid Lua State") || s0.is_empty() {
        return Ok(None);
    }
    for idx in 1..36u32 {
        if hot_indices.contains(&idx) {
            continue;
        }
        let resp = exec_in_state(stream, idx, probe_lua).await?;
        if resp.contains("Invalid Lua State") || resp.contains("Bad lua state") {
            break;
        }
        if resp.contains(&needle) {
            return Ok(Some(idx));
        }
    }
    Ok(None)
}

/// Polls FireTuner gently every 2.5s (opening & closing cleanly on each check so port 4318 is
/// never wedged and the menu never stutters) until `target_ctx` is ready, then runs `action`.
async fn wait_and_run_in_context(
    target_ctx: &str,
    hot_indices: &[u32],
    max_wait_secs: u64,
    lua_action: &str,
) -> Result<(u32, String)> {
    let deadline = std::time::Instant::now() + Duration::from_secs(max_wait_secs);
    loop {
        if let Ok(Ok(mut stream)) =
            tokio::time::timeout(Duration::from_millis(800), TcpStream::connect(TUNER_ADDR)).await
        {
            if let Ok(Some(idx)) = probe_target_once(&mut stream, target_ctx, hot_indices).await {
                let out = exec_in_state(&mut stream, idx, lua_action).await?;
                drop(stream); // Always release exclusive FireTuner port immediately!
                return Ok((idx, out));
            }
            drop(stream);
        }
        if std::time::Instant::now() >= deadline {
            bail!(
                "Timed out waiting for Civ 6 '{}' screen after {}s",
                target_ctx,
                max_wait_secs
            );
        }
        tokio::time::sleep(Duration::from_millis(2500)).await;
    }
}

/// Automatically drives Civ 6 straight onto the LAN Host Game Setup screen with `GAME_NAME = game_tag`.
pub async fn open_lan_host_screen(game_tag: &str) -> Result<String> {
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

    let (idx, out) = wait_and_run_in_context("HostGame", &[14, 13, 15, 12], 90, &lua).await?;
    Ok(format!(
        "Opened Civ 6 LAN Host Game screen (state {}, tag '{}'): {}",
        idx,
        game_tag,
        out.replace('\n', " | ")
    ))
}

/// Automatically drives friend's Civ 6 onto the Local Network Lobby screen and joins `game_tag`.
pub async fn auto_join_lan_lobby(game_tag: &str) -> Result<String> {
    let open_lua = concat!(
        "GameConfiguration.SetToDefaults(GameModeTypes.LAN); ",
        "LuaEvents.ChangeMPLobbyMode('STANDARD_LAN'); ",
        "UIManager:QueuePopup(ContextPtr, PopupPriority.Current);"
    );
    let (lobby_idx, _) = wait_and_run_in_context("Lobby", &[7, 6, 8, 5], 90, open_lua).await?;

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
        tokio::time::sleep(Duration::from_secs(2)).await;
        if let Ok(Ok(mut stream)) =
            tokio::time::timeout(Duration::from_millis(800), TcpStream::connect(TUNER_ADDR)).await
        {
            if let Ok(out) = exec_in_state(&mut stream, lobby_idx, &join_lua).await {
                if out.contains("AUTO_JOINED:") {
                    return Ok(format!(
                        "Auto-joined Host lobby '{}' (state {})!",
                        game_tag, lobby_idx
                    ));
                }
            }
        }
    }

    Ok(format!(
        "Opened Local Network lobby browser (state {}); click '{}' to join.",
        lobby_idx, game_tag
    ))
}
