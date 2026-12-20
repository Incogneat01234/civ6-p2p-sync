use core::ffi::c_void;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleA;
use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_READWRITE};

#[repr(C)]
struct ImageDosHeader {
    e_magic: u16,
    _pad: [u8; 58],
    e_lfanew: i32,
}

#[repr(C)]
struct ImageImportDescriptor {
    original_first_thunk: u32,
    time_date_stamp: u32,
    forwarder_chain: u32,
    name: u32,
    first_thunk: u32,
}

/// Target import matcher: either by ASCII name or by ordinal number.
#[derive(Clone, Copy)]
pub enum ImportTarget<'a> {
    Name(&'a str),
    Ordinal(u16),
}

/// Patches a single IAT entry in the main executable module (`GetModuleHandleA(NULL)`).
/// Returns the original function pointer on success.
pub unsafe fn hook_iat(
    dll_name: &str,
    target: ImportTarget<'_>,
    replacement: *const c_void,
) -> Option<*const c_void> {
    let base = GetModuleHandleA(core::ptr::null()) as *const u8;
    if base.is_null() {
        return None;
    }

    let dos = &*(base as *const ImageDosHeader);
    if dos.e_magic != 0x5A4D {
        return None;
    }

    let pe = base.add(dos.e_lfanew as usize);
    if *(pe as *const u32) != 0x0000_4550 {
        return None;
    }

    // PE32+ OptionalHeader starts at pe + 24; Import DataDirectory[1] is at opt + 120 (pe + 144).
    let import_rva = *(pe.add(24 + 120) as *const u32);
    if import_rva == 0 {
        return None;
    }

    let mut desc = base.add(import_rva as usize) as *const ImageImportDescriptor;
    while (*desc).name != 0 {
        let name_ptr = base.add((*desc).name as usize) as *const i8;
        let mod_name = cstr_to_str(name_ptr);
        if mod_name.eq_ignore_ascii_case(dll_name) {
            let orig_rva = if (*desc).original_first_thunk != 0 {
                (*desc).original_first_thunk
            } else {
                (*desc).first_thunk
            };
            let mut orig_thunk = base.add(orig_rva as usize) as *const u64;
            let mut iat_thunk = base.add((*desc).first_thunk as usize) as *mut usize;

            while *orig_thunk != 0 {
                let val = *orig_thunk;
                let matched = match target {
                    ImportTarget::Ordinal(ord) => {
                        (val & (1u64 << 63)) != 0 && ((val & 0xFFFF) as u16) == ord
                    }
                    ImportTarget::Name(want) => {
                        if (val & (1u64 << 63)) == 0 {
                            let hint_name = base.add((val & 0x7FFF_FFFF) as usize);
                            let fn_name = cstr_to_str(hint_name.add(2) as *const i8);
                            fn_name == want
                        } else {
                            false
                        }
                    }
                };

                if matched {
                    let mut old_prot = 0u32;
                    if VirtualProtect(
                        iat_thunk as *const c_void,
                        core::mem::size_of::<usize>(),
                        PAGE_READWRITE,
                        &mut old_prot,
                    ) != 0
                    {
                        let orig_fn = *iat_thunk as *const c_void;
                        *iat_thunk = replacement as usize;
                        let mut tmp = 0u32;
                        VirtualProtect(
                            iat_thunk as *const c_void,
                            core::mem::size_of::<usize>(),
                            old_prot,
                            &mut tmp,
                        );
                        return Some(orig_fn);
                    }
                    return None;
                }

                orig_thunk = orig_thunk.add(1);
                iat_thunk = iat_thunk.add(1);
            }
        }
        desc = desc.add(1);
    }

    None
}

unsafe fn cstr_to_str<'a>(ptr: *const i8) -> &'a str {
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    let slice = core::slice::from_raw_parts(ptr as *const u8, len);
    core::str::from_utf8(slice).unwrap_or("")
}
