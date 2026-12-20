use anyhow::{bail, Context, Result};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TUNER_ADDR: &str = "127.0.0.1:4318";
const MSG_TYPE_COMMAND: u32 = 3;

/// Ensures `EnableTuner 1` is set in `%LOCALAPPDATA%\Firaxis Games\Sid Meier's Civilization VI\AppOptions.txt`
/// so Civ 6 exposes its loopback-only FireTuner Lua TCP server on `127.0.0.1:4318`.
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
    if text.contains("EnableTuner 0") {
        let updated = text.replace("EnableTuner 0", "EnableTuner 1");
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
    while buf.last() == Some(&0) {
        buf.pop();
    }
    Ok(Some((msg_type, String::from_utf8_lossy(&buf).into_owned())))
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

/// Queries Civ 6 (`LSQ`) for all active Lua states and returns `(index, name)` pairs.
pub async fn list_lua_states(stream: &mut TcpStream) -> Result<Vec<(u32, String)>> {
    // Drain any banner packets first
    while recv_packet(stream, 150).await?.is_some() {}

    send_packet(stream, MSG_TYPE_COMMAND, "LSQ").await?;
    let mut states = Vec::new();
    let mut idx = 0u32;
    while let Some((_t, text)) = recv_packet(stream, 400).await? {
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            // Format varies by build: either "0:MainMenu" or sequential state names
            if let Some((num, name)) = trimmed.split_once(':') {
                if let Ok(parsed) = num.trim().parse::<u32>() {
                    states.push((parsed, name.trim().to_string()));
                    continue;
                }
            }
            states.push((idx, trimmed.to_string()));
            idx += 1;
        }
    }
    Ok(states)
}

/// Executes a Lua snippet inside the specified FireTuner Lua state index.
pub async fn exec_in_state(stream: &mut TcpStream, state_idx: u32, lua_code: &str) -> Result<String> {
    let cmd = format!("CMD:{}:{}", state_idx, lua_code);
    send_packet(stream, MSG_TYPE_COMMAND, &cmd).await?;
    let mut reply = String::new();
    while let Some((_t, text)) = recv_packet(stream, 400).await? {
        if !text.is_empty() {
            reply.push_str(&text);
            reply.push('\n');
        }
    }
    Ok(reply)
}

/// Connects to Civ 6 via FireTuner TCP 4318, locates `MultiplayerSelect` (or `MainMenu`),
/// and opens the stock LAN Host Game screen with `GAME_NAME = game_tag` pre-filled.
pub async fn open_lan_host_screen(game_tag: &str) -> Result<String> {
    let mut stream = connect_with_retry(25).await?;
    let states = list_lua_states(&mut stream).await?;
    let target = states
        .iter()
        .find(|(_, name)| name.eq_ignore_ascii_case("MultiplayerSelect") || name.contains("MultiplayerSelect"))
        .or_else(|| states.iter().find(|(_, name)| name.contains("MainMenu")));

    let Some((idx, state_name)) = target else {
        bail!(
            "MultiplayerSelect/MainMenu Lua state not found (states seen: {})",
            states.len()
        );
    };

    let lua = if state_name.contains("MultiplayerSelect") {
        format!(
            concat!(
                "GameConfiguration.SetToDefaults(GameModeTypes.LAN); ",
                "LuaEvents.ChangeMPLobbyMode(MPLobbyTypes.STANDARD_LAN); ",
                "GameConfiguration.SetValue('GAME_NAME', '{}'); ",
                "UIManager:QueuePopup(Controls.HostGameScreen, PopupPriority.Current); ",
                "print('[C6P2P] OPENED_LAN_HOST_SCREEN');"
            ),
            game_tag
        )
    } else {
        format!(
            concat!(
                "GameConfiguration.SetToDefaults(GameModeTypes.LAN); ",
                "GameConfiguration.SetValue('GAME_NAME', '{}'); ",
                "Events.SetGameEntryMethod('Host Multiplayer'); ",
                "Network.HostGame(ServerType.SERVER_TYPE_LAN); ",
                "print('[C6P2P] DIRECT_HOST_LAN');"
            ),
            game_tag
        )
    };

    let out = exec_in_state(&mut stream, *idx, &lua).await?;
    Ok(format!(
        "Opened Civ 6 LAN Host screen via FireTuner state {} ({}): {}",
        idx,
        state_name,
        out.trim()
    ))
}

/// Connects to Civ 6 via FireTuner TCP 4318, opens the stock LAN Lobby browser,
/// refreshes the game list, and auto-joins the Host room matching `game_tag`.
pub async fn auto_join_lan_lobby(game_tag: &str) -> Result<String> {
    let mut stream = connect_with_retry(25).await?;
    let states = list_lua_states(&mut stream).await?;

    if let Some((idx, _)) = states.iter().find(|(_, n)| n.contains("MultiplayerSelect")) {
        let open_lua = concat!(
            "GameConfiguration.SetToDefaults(GameModeTypes.LAN); ",
            "LuaEvents.ChangeMPLobbyMode(MPLobbyTypes.STANDARD_LAN); ",
            "UIManager:QueuePopup(Controls.LobbyScreen, PopupPriority.Current);"
        );
        let _ = exec_in_state(&mut stream, *idx, open_lua).await;
    }

    // Give LobbyScreen a moment to initialize, then poll Matchmaking.GetGameList() and join exact GAME_TAG
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let states2 = list_lua_states(&mut stream).await?;
    let lobby_state = states2
        .iter()
        .find(|(_, n)| n.eq_ignore_ascii_case("Lobby") || n.ends_with("/Lobby") || n.ends_with("\\Lobby"))
        .or_else(|| states2.iter().find(|(_, n)| n.contains("MultiplayerSelect")));

    let Some((lidx, lname)) = lobby_state else {
        bail!("Lobby Lua state not found");
    };

    let join_lua = format!(
        concat!(
            "Matchmaking.InitLobby(LobbyTypes.LOBBY_LAN); ",
            "Matchmaking.RefreshGameList(); ",
            "local list = Matchmaking.GetGameList() or {{}}; ",
            "for _, g in ipairs(list) do ",
            "  if g.serverName == '{}' or '{}' == '' then ",
            "    Network.JoinGame(g.serverID); ",
            "    print('[C6P2P] AUTO_JOINED ' .. tostring(g.serverName)); ",
            "    return; ",
            "  end ",
            "end"
        ),
        game_tag, game_tag
    );

    for _ in 0..10 {
        let out = exec_in_state(&mut stream, *lidx, &join_lua).await?;
        if out.contains("AUTO_JOINED") {
            return Ok(format!("Auto-joined Host lobby '{}' via FireTuner ({})", game_tag, lname));
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    Ok(format!(
        "Opened Local Network lobby browser ({}); click '{}' to join.",
        lname, game_tag
    ))
}
