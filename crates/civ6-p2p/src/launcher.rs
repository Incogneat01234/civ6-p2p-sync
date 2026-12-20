use anyhow::{bail, Context, Result};
use civ6_protocol::HookSessionConfig;
use std::ffi::OsStr;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::{
    CreateRemoteThread, OpenProcess, WaitForSingleObject, INFINITE, PROCESS_CREATE_THREAD,
    PROCESS_QUERY_INFORMATION, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};

/// Writes `session.json` so `civ6_hook.dll` picks up proxy ports and sync-fix settings on attach.
pub fn write_hook_config(cfg: &HookSessionConfig) -> Result<PathBuf> {
    let path = HookSessionConfig::default_config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(cfg)?;
    fs::write(&path, json)?;
    Ok(path)
}

/// Finds a running Civ 6 process (`CivilizationVI.exe` or `CivilizationVI_DX12.exe`).
pub fn find_running_civ6_pid() -> Result<Option<(u32, String)>> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            bail!("CreateToolhelp32Snapshot failed");
        }
        let mut entry: PROCESSENTRY32W = core::mem::zeroed();
        entry.dwSize = core::mem::size_of::<PROCESSENTRY32W>() as u32;

        let mut found = None;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if name.eq_ignore_ascii_case("CivilizationVI.exe")
                    || name.eq_ignore_ascii_case("CivilizationVI_DX12.exe")
                {
                    found = Some((entry.th32ProcessID, name));
                    break;
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        Ok(found)
    }
}

/// Searches user override and standard Steam install locations for `CivilizationVI.exe` (DX11).
pub fn find_civ6_executable(override_path: Option<&str>) -> Option<PathBuf> {
    if let Some(custom) = override_path {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.exists() {
                return Some(p);
            }
        }
    }
    let candidates = [
        r"C:\Program Files (x86)\Steam\steamapps\common\Sid Meier's Civilization VI\Base\Binaries\Win64Steam\CivilizationVI.exe",
        r"C:\Program Files\Steam\steamapps\common\Sid Meier's Civilization VI\Base\Binaries\Win64Steam\CivilizationVI.exe",
        r"D:\SteamLibrary\steamapps\common\Sid Meier's Civilization VI\Base\Binaries\Win64Steam\CivilizationVI.exe",
        r"E:\SteamLibrary\steamapps\common\Sid Meier's Civilization VI\Base\Binaries\Win64Steam\CivilizationVI.exe",
        r"F:\SteamLibrary\steamapps\common\Sid Meier's Civilization VI\Base\Binaries\Win64Steam\CivilizationVI.exe",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// Ensures Civ 6 is running (launching DX11 if needed) and injects `civ6_hook.dll`.
pub async fn ensure_civ6_attached(role: &str, exe_override: Option<&str>) -> Result<String> {
    let log_path = HookSessionConfig::default_config_path()
        .parent()
        .unwrap()
        .join("hook.log")
        .to_string_lossy()
        .into_owned();
    let cfg = HookSessionConfig {
        role: role.to_string(),
        local_discovery_proxy_port: 62910,
        local_session_proxy_port: 62057,
        isolated_mods_dir: None,
        enable_sync_fix: true,
        log_path,
    };
    write_hook_config(&cfg)?;
    let dll = find_hook_dll()?;

    let (pid, name) = if let Some(found) = find_running_civ6_pid()? {
        found
    } else {
        // Launch via Steam URI by default so SteamAPI_RestartAppIfNecessary doesn't kill & relaunch unhooked,
        // or use explicit custom override exe when configured.
        if let Some(custom) = exe_override.filter(|s| !s.trim().is_empty()) {
            let exe = PathBuf::from(custom.trim());
            let dir = exe.parent().unwrap_or_else(|| Path::new("."));
            std::process::Command::new(&exe)
                .current_dir(dir)
                .spawn()
                .with_context(|| format!("launch {}", exe.display()))?;
        } else {
            let _ = std::process::Command::new("cmd")
                .args(["/C", "start", "", "steam://rungameid/289070"])
                .spawn();
        }

        // Wait up to 35s for a surviving CivilizationVI*.exe PID (handles Steam relaunch transitions cleanly).
        let mut stable_pid: Option<(u32, String)> = None;
        let mut last_seen_pid: Option<u32> = None;
        let mut stable_ticks = 0u32;
        for _ in 0..70 {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            if let Some((cur_pid, cur_name)) = find_running_civ6_pid()? {
                if last_seen_pid == Some(cur_pid) {
                    stable_ticks += 1;
                    if stable_ticks >= 4 {
                        stable_pid = Some((cur_pid, cur_name));
                        break;
                    }
                } else {
                    last_seen_pid = Some(cur_pid);
                    stable_ticks = 0;
                }
            }
        }
        stable_pid.context("Launched Civ 6 via Steam, waiting for game window (click Attach Civ 6 once loaded)")?
    };

    inject_hook_dll(pid, &dll)?;
    Ok(format!("Hooked {} (PID {})", name, pid))
}

const EMBEDDED_HOOK_DLL: &[u8] = include_bytes!(env!("CIV6_HOOK_DLL_PATH"));

/// Extracts the embedded `civ6_hook.dll` into `%LOCALAPPDATA%\Civ6P2P\bin\civ6_hook.dll`
/// (verifying BLAKE3 hash so it only writes when updated), enabling a single-file `.exe`.
pub fn find_hook_dll() -> Result<PathBuf> {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
    let bin_dir = PathBuf::from(base).join("Civ6P2P").join("bin");
    fs::create_dir_all(&bin_dir)?;
    let dll_path = bin_dir.join("civ6_hook.dll");

    let expected_hash = blake3::hash(EMBEDDED_HOOK_DLL).to_hex().to_string();
    let needs_write = match civ6_protocol::manifest::hash_file(&dll_path) {
        Ok((_, actual)) => actual != expected_hash,
        Err(_) => true,
    };
    if needs_write {
        fs::write(&dll_path, EMBEDDED_HOOK_DLL)
            .with_context(|| format!("extract embedded civ6_hook.dll to {}", dll_path.display()))?;
    }
    Ok(dll_path)
}

/// Injects `civ6_hook.dll` into a running Civ 6 process via LoadLibraryW.
pub fn inject_hook_dll(pid: u32, dll_path: &Path) -> Result<()> {
    let abs_path = fs::canonicalize(dll_path)?;
    // Strip verbatim \\?\ prefix because LoadLibraryW handles normal paths cleanly.
    let path_str = abs_path.to_string_lossy();
    let clean_str = path_str.strip_prefix(r"\\?\").unwrap_or(&path_str);
    let wide: Vec<u16> = OsStr::new(clean_str)
        .encode_wide()
        .chain(core::iter::once(0))
        .collect();
    let byte_len = wide.len() * 2;

    unsafe {
        let access = PROCESS_CREATE_THREAD
            | PROCESS_QUERY_INFORMATION
            | PROCESS_VM_OPERATION
            | PROCESS_VM_WRITE
            | PROCESS_VM_READ;
        let proc_handle = OpenProcess(access, 0, pid);
        if proc_handle.is_null() {
            bail!("OpenProcess(PID {}) failed (try running elevated if Civ 6 is elevated)", pid);
        }

        let remote_mem = VirtualAllocEx(
            proc_handle,
            core::ptr::null(),
            byte_len,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        if remote_mem.is_null() {
            CloseHandle(proc_handle);
            bail!("VirtualAllocEx failed");
        }

        let mut written = 0usize;
        let ok = WriteProcessMemory(
            proc_handle,
            remote_mem,
            wide.as_ptr() as *const core::ffi::c_void,
            byte_len,
            &mut written,
        );
        if ok == 0 {
            VirtualFreeEx(proc_handle, remote_mem, 0, MEM_RELEASE);
            CloseHandle(proc_handle);
            bail!("WriteProcessMemory failed");
        }

        let k32 = GetModuleHandleA(b"kernel32.dll\0".as_ptr());
        let load_lib = GetProcAddress(k32, b"LoadLibraryW\0".as_ptr());
        if load_lib.is_none() {
            VirtualFreeEx(proc_handle, remote_mem, 0, MEM_RELEASE);
            CloseHandle(proc_handle);
            bail!("GetProcAddress(LoadLibraryW) failed");
        }

        let thread = CreateRemoteThread(
            proc_handle,
            core::ptr::null(),
            0,
            core::mem::transmute(load_lib),
            remote_mem,
            0,
            core::ptr::null_mut(),
        );
        if thread.is_null() {
            VirtualFreeEx(proc_handle, remote_mem, 0, MEM_RELEASE);
            CloseHandle(proc_handle);
            bail!("CreateRemoteThread failed");
        }

        WaitForSingleObject(thread, INFINITE);
        CloseHandle(thread);
        VirtualFreeEx(proc_handle, remote_mem, 0, MEM_RELEASE);
        CloseHandle(proc_handle);
    }
    Ok(())
}
