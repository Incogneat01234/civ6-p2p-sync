#![allow(non_snake_case)]

mod iat;
mod sync_fix;
mod winsock;

use civ6_protocol::HookSessionConfig;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{BOOL, HINSTANCE, TRUE};
use windows_sys::Win32::System::SystemServices::{DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH};
use windows_sys::Win32::System::Threading::CreateThread;

static LOG_FILE: OnceLock<Mutex<fs::File>> = OnceLock::new();
static CONFIG: OnceLock<HookSessionConfig> = OnceLock::new();

pub fn log_line(msg: &str) {
    if let Some(m) = LOG_FILE.get() {
        if let Ok(mut f) = m.lock() {
            let _ = writeln!(f, "[civ6_hook] {}", msg);
            let _ = f.flush();
        }
    }
}

pub fn session_config() -> Option<&'static HookSessionConfig> {
    CONFIG.get()
}

fn init_logging(path: &str) {
    if let Some(parent) = std::path::Path::new(path).parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = LOG_FILE.set(Mutex::new(f));
    }
}

unsafe extern "system" fn bootstrap_thread(_: *mut core::ffi::c_void) -> u32 {
    let cfg_path = HookSessionConfig::default_config_path();
    let cfg = fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|s| serde_json::from_str::<HookSessionConfig>(&s).ok())
        .unwrap_or_else(|| HookSessionConfig {
            role: "client".to_string(),
            local_discovery_proxy_port: 62910,
            local_session_proxy_port: 62057,
            isolated_mods_dir: None,
            enable_sync_fix: true,
            log_path: cfg_path
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."))
                .join("hook.log")
                .to_string_lossy()
                .into_owned(),
        });

    init_logging(&cfg.log_path);
    log_line(&format!(
        "Attached to Civ 6 | role={} discovery_proxy={} session_proxy={} sync_fix={}",
        cfg.role,
        cfg.local_discovery_proxy_port,
        cfg.local_session_proxy_port,
        cfg.enable_sync_fix
    ));
    let _ = CONFIG.set(cfg);

    // 1. Install Winsock IAT hooks for LAN UDP 62900..62999 and 62056.
    winsock::install_hooks();

    // 2. Pin FPU determinism and scan/patch FGameSyncManager.
    if session_config().map(|c| c.enable_sync_fix).unwrap_or(true) {
        sync_fix::initialize_sync_fix();
    }

    0
}

#[no_mangle]
pub unsafe extern "system" fn DllMain(
    _hinst: HINSTANCE,
    reason: u32,
    _reserved: *mut core::ffi::c_void,
) -> BOOL {
    match reason {
        DLL_PROCESS_ATTACH => {
            CreateThread(
                core::ptr::null(),
                0,
                Some(bootstrap_thread),
                core::ptr::null_mut(),
                0,
                core::ptr::null_mut(),
            );
        }
        DLL_PROCESS_DETACH => {
            log_line("Detaching civ6_hook");
        }
        _ => {}
    }
    TRUE
}
