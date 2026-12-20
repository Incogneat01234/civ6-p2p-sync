use crate::iat::{hook_iat, ImportTarget};
use crate::{log_line, session_config};
use civ6_protocol::{CIV6_LAN_DISCOVERY_PORT, CIV6_LAN_DISCOVERY_PORT_END, CIV6_LAN_SESSION_PORT};
use core::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, SOCKADDR, SOCKADDR_IN, SOCKET, WSABUF,
};
use windows_sys::Win32::System::IO::OVERLAPPED;

type SendToFn = unsafe extern "system" fn(
    s: SOCKET,
    buf: *const u8,
    len: i32,
    flags: i32,
    to: *const SOCKADDR,
    tolen: i32,
) -> i32;

type WsaSendToFn = unsafe extern "system" fn(
    s: SOCKET,
    lp_buffers: *const WSABUF,
    dw_buffer_count: u32,
    lp_number_of_bytes_sent: *mut u32,
    dw_flags: u32,
    lp_to: *const SOCKADDR,
    i_to_len: i32,
    lp_overlapped: *mut OVERLAPPED,
    lp_completion_routine: *const c_void,
) -> i32;

type BindFn = unsafe extern "system" fn(s: SOCKET, name: *const SOCKADDR, namelen: i32) -> i32;

static ORIG_SENDTO: AtomicUsize = AtomicUsize::new(0);
static ORIG_WSASENDTO: AtomicUsize = AtomicUsize::new(0);
static ORIG_BIND: AtomicUsize = AtomicUsize::new(0);

fn is_discovery_port(port: u16) -> bool {
    (CIV6_LAN_DISCOVERY_PORT..=CIV6_LAN_DISCOVERY_PORT_END).contains(&port)
}

fn is_broadcast_ipv4(ip_be: u32) -> bool {
    let octets = ip_be.to_ne_bytes();
    // 255.255.255.255 or *.255 subnet broadcast
    ip_be == 0xFFFF_FFFF || octets[3] == 255
}

/// Rewrites Civ 6 LAN broadcast discovery packets (UDP 62900..=62999) and
/// remote session packets (UDP 62056) to our local P2P loopback proxy.
unsafe fn maybe_rewrite_dest(to: *const SOCKADDR, tolen: i32) -> Option<SOCKADDR_IN> {
    if to.is_null() || (tolen as usize) < core::mem::size_of::<SOCKADDR_IN>() {
        return None;
    }
    let sin = &*(to as *const SOCKADDR_IN);
    if sin.sin_family != AF_INET {
        return None;
    }
    let port = u16::from_be(sin.sin_port);
    let ip_be = sin.sin_addr.S_un.S_addr;
    let cfg = session_config()?;

    if is_discovery_port(port) && is_broadcast_ipv4(ip_be) {
        let mut rewritten = *sin;
        // 127.0.0.1 in network byte order
        rewritten.sin_addr.S_un.S_addr = u32::from_ne_bytes([127, 0, 0, 1]);
        rewritten.sin_port = cfg.local_discovery_proxy_port.to_be();
        return Some(rewritten);
    }

    // If a client is joining a discovered room on loopback session port, ensure it hits our proxy.
    if port == CIV6_LAN_SESSION_PORT && cfg.role == "client" {
        let mut rewritten = *sin;
        rewritten.sin_addr.S_un.S_addr = u32::from_ne_bytes([127, 0, 0, 1]);
        rewritten.sin_port = cfg.local_session_proxy_port.to_be();
        return Some(rewritten);
    }

    None
}

unsafe extern "system" fn hooked_sendto(
    s: SOCKET,
    buf: *const u8,
    len: i32,
    flags: i32,
    to: *const SOCKADDR,
    tolen: i32,
) -> i32 {
    let orig: SendToFn = core::mem::transmute(ORIG_SENDTO.load(Ordering::Relaxed));
    if let Some(rewritten) = maybe_rewrite_dest(to, tolen) {
        return orig(
            s,
            buf,
            len,
            flags,
            &rewritten as *const SOCKADDR_IN as *const SOCKADDR,
            core::mem::size_of::<SOCKADDR_IN>() as i32,
        );
    }
    orig(s, buf, len, flags, to, tolen)
}

unsafe extern "system" fn hooked_wsasendto(
    s: SOCKET,
    lp_buffers: *const WSABUF,
    dw_buffer_count: u32,
    lp_number_of_bytes_sent: *mut u32,
    dw_flags: u32,
    lp_to: *const SOCKADDR,
    i_to_len: i32,
    lp_overlapped: *mut OVERLAPPED,
    lp_completion_routine: *const c_void,
) -> i32 {
    let orig: WsaSendToFn = core::mem::transmute(ORIG_WSASENDTO.load(Ordering::Relaxed));
    if let Some(rewritten) = maybe_rewrite_dest(lp_to, i_to_len) {
        return orig(
            s,
            lp_buffers,
            dw_buffer_count,
            lp_number_of_bytes_sent,
            dw_flags,
            &rewritten as *const SOCKADDR_IN as *const SOCKADDR,
            core::mem::size_of::<SOCKADDR_IN>() as i32,
            lp_overlapped,
            lp_completion_routine,
        );
    }
    orig(
        s,
        lp_buffers,
        dw_buffer_count,
        lp_number_of_bytes_sent,
        dw_flags,
        lp_to,
        i_to_len,
        lp_overlapped,
        lp_completion_routine,
    )
}

unsafe extern "system" fn hooked_bind(s: SOCKET, name: *const SOCKADDR, namelen: i32) -> i32 {
    let orig: BindFn = core::mem::transmute(ORIG_BIND.load(Ordering::Relaxed));
    if !name.is_null() && (namelen as usize) >= core::mem::size_of::<SOCKADDR_IN>() {
        let sin = &*(name as *const SOCKADDR_IN);
        if sin.sin_family == AF_INET {
            let port = u16::from_be(sin.sin_port);
            if is_discovery_port(port) || port == CIV6_LAN_SESSION_PORT {
                log_line(&format!("Civ 6 bound UDP port {}", port));
            }
        }
    }
    orig(s, name, namelen)
}

pub unsafe fn install_hooks() {
    // Civ 6 imports sendto as WS2_32 ordinal #20 and bind as ordinal #2, plus WSASendTo by name.
    if let Some(orig) = hook_iat(
        "WS2_32.dll",
        ImportTarget::Ordinal(20),
        hooked_sendto as *const c_void,
    )
    .or_else(|| {
        hook_iat(
            "WS2_32.dll",
            ImportTarget::Name("sendto"),
            hooked_sendto as *const c_void,
        )
    }) {
        ORIG_SENDTO.store(orig as usize, Ordering::Relaxed);
        log_line("Hooked WS2_32!sendto");
    } else {
        log_line("WARNING: Failed to hook WS2_32!sendto");
    }

    if let Some(orig) = hook_iat(
        "WS2_32.dll",
        ImportTarget::Name("WSASendTo"),
        hooked_wsasendto as *const c_void,
    ) {
        ORIG_WSASENDTO.store(orig as usize, Ordering::Relaxed);
        log_line("Hooked WS2_32!WSASendTo");
    }

    if let Some(orig) = hook_iat(
        "WS2_32.dll",
        ImportTarget::Ordinal(2),
        hooked_bind as *const c_void,
    )
    .or_else(|| {
        hook_iat(
            "WS2_32.dll",
            ImportTarget::Name("bind"),
            hooked_bind as *const c_void,
        )
    }) {
        ORIG_BIND.store(orig as usize, Ordering::Relaxed);
        log_line("Hooked WS2_32!bind");
    }
}
