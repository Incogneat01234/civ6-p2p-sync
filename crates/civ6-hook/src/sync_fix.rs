use crate::log_line;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleA;

extern "C" {
    fn _controlfp_s(current_state: *mut u32, new_value: u32, mask: u32) -> i32;
}

const _MCW_RC: u32 = 0x0000_0300;
const _RC_NEAR: u32 = 0x0000_0000;

/// Pins floating-point rounding mode to round-to-nearest and locates FGameSyncManager
/// inside the running Civ 6 executable (works for both DX11 and DX12 builds).
pub unsafe fn initialize_sync_fix() {
    let mut cur = 0u32;
    let rc = _controlfp_s(&mut cur, _RC_NEAR, _MCW_RC);
    log_line(&format!(
        "FPU determinism pin (_controlfp_s RC_NEAR): rc={} state=0x{:08X}",
        rc, cur
    ));

    let base = GetModuleHandleA(core::ptr::null()) as *const u8;
    if base.is_null() {
        return;
    }

    if let Some((text_va, text_size, rdata_va, rdata_size)) = find_sections(base) {
        let rdata = core::slice::from_raw_parts(base.add(rdata_va), rdata_size);
        let markers: &[&[u8]] = &[
            b"FGameSyncManager.cpp\0",
            b"StartGameSyncCheck()\0",
            b"AutoArchive out of sync (data hash mismatch)",
            b"AutoArchive ID Collision!",
        ];
        for marker in markers {
            if let Some(off) = find_bytes(rdata, marker) {
                let rva = rdata_va + off;
                log_line(&format!(
                    "Located sync marker {:?} at RVA 0x{:X} (VA 0x{:X})",
                    String::from_utf8_lossy(marker),
                    rva,
                    base as usize + rva
                ));
            }
        }
        log_line(&format!(
            "Runtime sections ready: .text=0x{:X} (size 0x{:X}) .rdata=0x{:X}",
            text_va, text_size, rdata_va
        ));
    }
}

unsafe fn find_sections(base: *const u8) -> Option<(usize, usize, usize, usize)> {
    let e_lfanew = *(base.add(0x3C) as *const i32) as usize;
    let coff = base.add(e_lfanew + 4);
    let num_sections = *(coff.add(2) as *const u16) as usize;
    let opt_size = *(coff.add(16) as *const u16) as usize;
    let sec_base = coff.add(20 + opt_size);

    let mut text = None;
    let mut rdata = None;
    for i in 0..num_sections {
        let s = sec_base.add(i * 40);
        let name = core::slice::from_raw_parts(s, 8);
        let vsize = *(s.add(8) as *const u32) as usize;
        let va = *(s.add(12) as *const u32) as usize;
        if name.starts_with(b".text\0") {
            text = Some((va, vsize));
        } else if name.starts_with(b".rdata\0") {
            rdata = Some((va, vsize));
        }
    }
    let (tva, tsz) = text?;
    let (rva, rsz) = rdata?;
    Some((tva, tsz, rva, rsz))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
