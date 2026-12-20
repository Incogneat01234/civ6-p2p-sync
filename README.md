# Civ 6 P2P Launcher (`Civ6P2P.exe`)

Single-file standalone P2P LAN launcher, temporary host-authoritative mod auto-sync, gameplay Lua desync auto-patcher, and GitHub auto-updater for *Sid Meier's Civilization VI* (Windows x64).

## Features

- **Single Portable Executable (`Civ6P2P.exe`):** Embeds `civ6_hook.dll` and extracts it automatically to `%LOCALAPPDATA%\Civ6P2P\bin\`. Zero separate DLLs, zero zip juggling, zero game-file modifications.
- **System Tray Persistence:** Closing the window (`X`) minimizes to the Windows system tray so players never accidentally drop their P2P match. Right-click the tray icon to reopen, restore original mods, or quit cleanly.
- **2–8+ Player P2P Group Lobby:** Uses `iroh` QUIC with automatic NAT hole-punching + relay fallback, copy-pasteable `CIV6-...` Join Codes, and unique loopback LAN slots (`127.0.0.2..254`).
- **Temporary Mod Auto-Sync & Crash-Safe Restore:**
  - Host reads active non-DLC mods from `Mods.sqlite` (resolving `LocalizedText` titles) and computes a BLAKE3 manifest.
  - Joining players delta-sync missing files P2P into a temporary `Documents\My Games\Sid Meier's Civilization VI\Mods\Civ6P2P_Session` folder (OneDrive-safe via `SHGetKnownFolderPath`), journaled in `%LOCALAPPDATA%\Civ6P2P\mod_journal.json`.
  - Original Workshop and personal mods are never modified and automatically restore when Civ 6 closes (or on next startup after a crash/reboot).
- **Gameplay-Only Lua MP-Safety Auto-Patcher:** Parses `.modinfo` `<AddGameplayScripts>` and rewrites non-deterministic gameplay `math.random()` calls to Civ 6's synchronized `Game.GetRandNum()` on sync without touching UI scripts or original Workshop files.
- **Steam Relaunch-Proof Hooking & Guided Launch Coach Card:** Launches via Steam (`steam://rungameid/289070`), waits for the surviving `CivilizationVI*.exe` PID, hooks `WS2_32` LAN discovery (`UDP 62900–62999`) + session (`UDP 62056`), pins FPU determinism (`_controlfp_s`), and guides players step-by-step into `Multiplayer -> Local Network`.
- **Built-in GitHub Releases Auto-Updater:** Checks `Incogneat01234/civ6-p2p-sync` Releases, downloads updated `Civ6P2P.exe`, atomically swaps the running binary, and relaunches.

## Download & Run

Download the latest `Civ6P2P.exe` from [Releases](https://github.com/Incogneat01234/civ6-p2p-sync/releases/latest) and double-click it.
