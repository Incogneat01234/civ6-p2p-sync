use anyhow::{Context, Result};
use std::fs;
use std::path::PathBuf;

const MODINFO: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Mod id="c6p2p001-77a1-4b2e-9c11-000000000001" version="3">
  <Properties>
    <Name>Civ 6 P2P AutoLobby Helper</Name>
    <Description>FrontEnd-only AutoHost/AutoJoin helper for Civ 6 P2P Launcher. AffectsSavedGames=0 so it never causes MP mod mismatches.</Description>
    <Authors>Civ6P2P</Authors>
    <AffectsSavedGames>0</AffectsSavedGames>
    <CompatibleVersions>1.2,2.0</CompatibleVersions>
  </Properties>
  <FrontEndActions>
    <ImportFiles id="Civ6P2P_FrontEnd_Import">
      <File>UI/Civ6P2P_Config.lua</File>
      <File>UI/Civ6P2P_AutoLobby.lua</File>
      <File>UI/LobbyTypes.lua</File>
    </ImportFiles>
  </FrontEndActions>
  <Files>
    <File>UI/Civ6P2P_Config.lua</File>
    <File>UI/Civ6P2P_AutoLobby.lua</File>
    <File>UI/LobbyTypes.lua</File>
  </Files>
</Mod>
"#;

/// Stock Civ 6 `LobbyTypes.lua` + safe FrontEnd hook into `MultiplayerSelect` context.
/// Civ 6 only runs `<ImportFiles>` (not `<AddUserInterfaces>`) in `<FrontEndActions>`,
/// and `MultiplayerSelect.lua` always includes `LobbyTypes` at FrontEnd startup.
const LOBBY_TYPES_LUA: &str = r#"-------------------------------------------------
-- Multiplayer Lobby Types (Stock + Civ6P2P FrontEnd Hook)
-------------------------------------------------
MPLobbyTypes = {
	STANDARD_INTERNET = "STANDARD_INTERNET",
	STANDARD_LAN = "STANDARD_LAN",
	PITBOSS_INTERNET = "PITBOSS_INTERNET",
	PITBOSS_LAN = "PITBOSS_LAN",
	HOTSEAT = "HOTSEAT",
	PLAYBYCLOUD = "PLAYBYCLOUD",
	CROSSPLAY_INTERNET = "CROSSPLAY_INTERNET",
};

function ServerTypeForMPLobbyType(mpLobbyType : string)
	local serverType = ServerType.SERVER_TYPE_NONE;
	if(mpLobbyType == MPLobbyTypes.STANDARD_INTERNET) then
		serverType = ServerType.SERVER_TYPE_INTERNET;
	elseif(mpLobbyType == MPLobbyTypes.STANDARD_LAN) then
		serverType = ServerType.SERVER_TYPE_LAN;
	elseif(mpLobbyType == MPLobbyTypes.PITBOSS_INTERNET or mpLobbyType == MPLobbyTypes.PITBOSS_LAN) then
		serverType = ServerType.SERVER_TYPE_STEAM;
	elseif(mpLobbyType == MPLobbyTypes.HOTSEAT) then
		serverType = ServerType.SERVER_TYPE_HOTSEAT;
	elseif(mpLobbyType == MPLobbyTypes.PLAYBYCLOUD) then
		serverType = ServerType.SERVER_TYPE_FIRAXIS_CLOUD;
	elseif(mpLobbyType == MPLobbyTypes.CROSSPLAY_INTERNET) then
		serverType = ServerType.SERVER_TYPE_CROSSPLAY;
	end
	return serverType;
end

function GameModeTypeForMPLobbyType(mpLobbyType : string)
	local gameMode = GameModeTypes.SINGLEPLAYER;
	if(mpLobbyType == MPLobbyTypes.STANDARD_INTERNET) then
		gameMode = GameModeTypes.INTERNET;
	elseif(mpLobbyType == MPLobbyTypes.STANDARD_LAN) then
		gameMode = GameModeTypes.LAN;
	elseif(mpLobbyType == MPLobbyTypes.PITBOSS_INTERNET or mpLobbyType == MPLobbyTypes.PITBOSS_LAN) then
		gameMode = GameModeTypes.SINGLEPLAYER;
	elseif(mpLobbyType == MPLobbyTypes.HOTSEAT) then
		gameMode = GameModeTypes.HOTSEAT;
	elseif(mpLobbyType == MPLobbyTypes.PLAYBYCLOUD) then
		gameMode = GameModeTypes.PLAYBYCLOUD;
	elseif(mpLobbyType == MPLobbyTypes.CROSSPLAY_INTERNET) then
		gameMode = GameModeTypes.CROSSPLAY;
	end
	return gameMode;
end

function LobbyTypeForMPLobbyType(mpLobbyType : string)
	local lobbyType = LobbyTypes.LOBBY_NONE;
	if(mpLobbyType == MPLobbyTypes.STANDARD_INTERNET) then
		lobbyType = LobbyTypes.LOBBY_INTERNET;
	elseif(mpLobbyType == MPLobbyTypes.STANDARD_LAN) then
		lobbyType = LobbyTypes.LOBBY_LAN;
	elseif(mpLobbyType == MPLobbyTypes.PITBOSS_INTERNET or mpLobbyType == MPLobbyTypes.PITBOSS_LAN) then
		lobbyType = LobbyTypes.LOBBY_SERVER;
	elseif(mpLobbyType == MPLobbyTypes.HOTSEAT) then
		lobbyType = LobbyTypes.LOBBY_NONE;
	elseif(mpLobbyType == MPLobbyTypes.PLAYBYCLOUD) then
		lobbyType = LobbyTypes.LOBBY_FIRAXIS_CLOUD;
	elseif(mpLobbyType == MPLobbyTypes.CROSSPLAY_INTERNET) then
		lobbyType = LobbyTypes.LOBBY_CROSSPLAY;
	end
	return lobbyType;
end

if ContextPtr ~= nil and ContextPtr:GetID() == "MultiplayerSelect" then
	include("Civ6P2P_AutoLobby");
end
"#;

const AUTOLOBBY_LUA: &str = r#"-- Civ 6 P2P FrontEnd AutoLobby (v0.5.1)
-- Runs inside MultiplayerSelect context with full access to Controls.HostGameScreen & Controls.LobbyScreen.
include("Civ6P2P_Config");

local S = ExposedMembers;
S.C6P2P_Consumed = S.C6P2P_Consumed or {};

local function logMarker(tag)
    print("[C6P2P] " .. tag .. " " .. tostring(C6P2P_NONCE or "none"));
end

logMarker("LOADED_ROLE_" .. tostring(C6P2P_ROLE or "NONE"));

if C6P2P_ROLE == nil or C6P2P_ROLE == "NONE" or S.C6P2P_Consumed[C6P2P_NONCE] then
    return;
end

local elapsed = 0;
local started = false;
local inFlight = false;
local attempts = 0;
local lastRefresh = 0;

local function tryJoinHost()
    if C6P2P_ROLE ~= "CLIENT" or inFlight then return; end
    local list = Matchmaking.GetGameList();
    if list == nil then return; end
    for _, g in ipairs(list) do
        if g.serverName == C6P2P_GAME_TAG or (C6P2P_GAME_TAG == "" and g.serverID ~= nil) then
            inFlight = true;
            attempts = attempts + 1;
            logMarker("JOINING");
            local ok = Network.JoinGame(g.serverID);
            if not ok then
                inFlight = false;
                logMarker("JOIN_CALL_FAILED");
            end
            return;
        end
    end
end

Events.MultiplayerGameListUpdated.Add(function()
    tryJoinHost();
end);

Events.MultiplayerJoinRoomComplete.Add(function()
    if C6P2P_ROLE == "HOST" then
        logMarker("HOST_READY");
    elseif C6P2P_ROLE == "CLIENT" then
        logMarker("CLIENT_JOINED");
    end
    ContextPtr:ClearUpdate();
end);

Events.MultiplayerJoinRoomFailed.Add(function(reason)
    inFlight = false;
    logMarker("JOIN_FAILED_" .. tostring(reason));
    if attempts >= 3 then
        ContextPtr:ClearUpdate();
    end
end);

ContextPtr:SetUpdate(function(dt)
    elapsed = elapsed + dt;
    -- Wait 2.0s so MainMenu settles cleanly
    if not started and elapsed >= 2.0 then
        started = true;
        S.C6P2P_Consumed[C6P2P_NONCE] = true;
        logMarker("CONSUMED");
        GameConfiguration.SetToDefaults(GameModeTypes.LAN);
        LuaEvents.ChangeMPLobbyMode(MPLobbyTypes.STANDARD_LAN);
        if C6P2P_ROLE == "HOST" then
            if C6P2P_GAME_TAG and #C6P2P_GAME_TAG > 0 then
                GameConfiguration.SetValue("GAME_NAME", C6P2P_GAME_TAG);
            end
            if Controls and Controls.HostGameScreen then
                logMarker("OPENING_HOST_SCREEN");
                UIManager:QueuePopup(Controls.HostGameScreen, PopupPriority.Current);
            else
                logMarker("FALLBACK_DIRECT_HOST");
                Events.SetGameEntryMethod("Host Multiplayer");
                Network.HostGame(ServerType.SERVER_TYPE_LAN);
            end
        elseif C6P2P_ROLE == "CLIENT" then
            if Controls and Controls.LobbyScreen then
                UIManager:QueuePopup(Controls.LobbyScreen, PopupPriority.Current);
            end
            Matchmaking.InitLobby(LobbyTypes.LOBBY_LAN);
            Matchmaking.RefreshGameList();
            lastRefresh = elapsed;
        end
    elseif started and C6P2P_ROLE == "CLIENT" and not inFlight then
        if elapsed - lastRefresh >= 3.0 then
            lastRefresh = elapsed;
            Matchmaking.RefreshGameList();
            tryJoinHost();
        end
        if elapsed >= 60.0 then
            logMarker("JOIN_TIMEOUT");
            ContextPtr:ClearUpdate();
        end
    end
end);
"#;

pub fn autolobby_root_dir() -> Result<PathBuf> {
    Ok(crate::mods::resolve_documents_dir()?
        .join("My Games")
        .join("Sid Meier's Civilization VI")
        .join("Mods")
        .join("Civ6P2P_AutoLobby"))
}

/// Atomically writes `Civ6P2P_Config.lua` so the FrontEnd helper knows its one-shot role.
pub fn write_autolobby_config(role: &str, nonce: &str, game_tag: &str) -> Result<PathBuf> {
    let root = autolobby_root_dir()?;
    let ui_dir = root.join("UI");
    fs::create_dir_all(&ui_dir)?;
    let cfg_path = ui_dir.join("Civ6P2P_Config.lua");
    let tmp_path = ui_dir.join("Civ6P2P_Config.lua.tmp");
    let content = format!(
        "-- Auto-generated by Civ6P2P Launcher (one-shot config)\nC6P2P_ROLE = {:?};\nC6P2P_NONCE = {:?};\nC6P2P_GAME_TAG = {:?};\n",
        role, nonce, game_tag
    );
    fs::write(&tmp_path, content)?;
    fs::rename(&tmp_path, &cfg_path)?;
    Ok(cfg_path)
}

/// Stages the bundled FrontEnd AutoLobby helper mod with default `ROLE = "NONE"`.
pub fn ensure_autolobby_mod_staged() -> Result<PathBuf> {
    let root = autolobby_root_dir()?;
    let ui_dir = root.join("UI");
    fs::create_dir_all(&ui_dir)?;
    fs::write(root.join("Civ6P2P_AutoLobby.modinfo"), MODINFO)?;
    fs::write(ui_dir.join("LobbyTypes.lua"), LOBBY_TYPES_LUA)?;
    fs::write(ui_dir.join("Civ6P2P_AutoLobby.lua"), AUTOLOBBY_LUA)?;
    let cfg = ui_dir.join("Civ6P2P_Config.lua");
    if !cfg.exists() {
        write_autolobby_config("NONE", "none", "")?;
    }
    Ok(root)
}

/// Resets `Civ6P2P_Config.lua` back to `NONE` so returning to Main Menu never re-triggers.
pub fn reset_autolobby_config() {
    let _ = write_autolobby_config("NONE", "none", "");
}

/// Locates Civ 6's `Lua.log` for watching `[C6P2P]` FrontEnd markers.
pub fn find_lua_log() -> Option<PathBuf> {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local)
            .join("Firaxis Games")
            .join("Sid Meier's Civilization VI")
            .join("Logs")
            .join("Lua.log");
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(docs) = crate::mods::resolve_documents_dir() {
        let p = docs
            .join("My Games")
            .join("Sid Meier's Civilization VI")
            .join("Logs")
            .join("Lua.log");
        if p.exists() {
            return Some(p);
        }
    }
    None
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
