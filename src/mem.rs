//! Low-level Win32 memory patching, IAT hooking, near-trampoline allocation, and debug logging

use std::{
    ffi::{CStr, c_void},
    ptr::{self, null_mut},
};

use windows::{
    Win32::System::{
        Diagnostics::Debug::{
            FlushInstructionCache, IMAGE_DIRECTORY_ENTRY_IMPORT, IMAGE_NT_HEADERS64,
            OutputDebugStringA,
        },
        LibraryLoader::GetModuleHandleA,
        Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
            PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
        },
        SystemServices::{
            IMAGE_DOS_HEADER, IMAGE_DOS_SIGNATURE, IMAGE_IMPORT_BY_NAME, IMAGE_IMPORT_DESCRIPTOR,
            IMAGE_ORDINAL_FLAG64,
        },
        Threading::GetCurrentProcess,
        WindowsProgramming::IMAGE_THUNK_DATA64,
    },
    core::PCSTR,
};

/// Size of an x86-64 indirect absolute jump stub: `ff 25 00 00 00 00 <u64 target>`
pub const TRAMPOLINE_STUB_SIZE: usize = 14;

/// Emits a line prefixed with `[wd_fixes]` to the Windows debug output stream
pub fn debug_log(message: &str) {
    let mut buf = Vec::with_capacity(12 + message.len() + 2);
    buf.extend_from_slice(b"[wd_fixes] ");
    buf.extend_from_slice(message.as_bytes());
    buf.push(b'\n');
    buf.push(0);
    unsafe { OutputDebugStringA(PCSTR(buf.as_ptr())) };
}

/// Verifies that `address` currently holds `expected`, then overwrites it with `replacement`.
/// Returns `1` if the patch was applied, or `0` on mismatch or failure
///
/// # Safety
/// `address` must be readable for `expected.len()` bytes
pub unsafe fn patch_bytes(address: *mut u8, expected: &[u8], replacement: &[u8]) -> usize {
    debug_assert_eq!(expected.len(), replacement.len());
    let current = unsafe { std::slice::from_raw_parts(address, expected.len()) };
    if current != expected {
        return 0;
    }

    let mut old_protect = PAGE_PROTECTION_FLAGS(0);
    if unsafe {
        VirtualProtect(
            address.cast(),
            replacement.len(),
            PAGE_EXECUTE_READWRITE,
            &mut old_protect,
        )
    }
    .is_err()
    {
        return 0;
    }

    unsafe {
        ptr::copy_nonoverlapping(replacement.as_ptr(), address, replacement.len());
        let _ = FlushInstructionCache(GetCurrentProcess(), Some(address.cast()), replacement.len());
        let _ = VirtualProtect(
            address.cast(),
            replacement.len(),
            old_protect,
            &mut old_protect,
        );
    }
    1
}

/// Overwrites a pointer-sized slot (such as an IAT or vtable entry) safely via `VirtualProtect`
///
/// # Safety
/// `slot` must be a valid, aligned pointer to a writable or protect-changeable pointer slot
pub unsafe fn write_ptr(slot: *mut *mut c_void, value: *mut c_void) -> bool {
    let mut old_protect = PAGE_PROTECTION_FLAGS(0);
    if unsafe {
        VirtualProtect(
            slot.cast(),
            size_of::<*mut c_void>(),
            PAGE_READWRITE,
            &mut old_protect,
        )
    }
    .is_err()
    {
        return false;
    }

    unsafe {
        ptr::write(slot, value);
        let _ = VirtualProtect(
            slot.cast(),
            size_of::<*mut c_void>(),
            old_protect,
            &mut old_protect,
        );
    }
    true
}

/// Computes an x86-64 `rel32` displacement from `from_next_rip` to `target`, if in range
pub fn within_rel32(from_next_rip: usize, target: usize) -> Option<i32> {
    let diff = (target as isize).checked_sub(from_next_rip as isize)?;
    i32::try_from(diff).ok()
}

/// Allocates a single 4 KiB RWX page within `rel32` reach of all `call_sites` near `base`
///
/// # Safety
/// `base` must be the base address of the loaded target module
pub unsafe fn alloc_near_trampoline(
    base: *const u8,
    call_sites: &[usize],
    stub_count: usize,
) -> *mut u8 {
    let base_addr = base as usize;
    let total_stub_bytes = stub_count * TRAMPOLINE_STUB_SIZE;

    let in_range = |candidate: usize| -> bool {
        if candidate < 0x0010_0000 {
            return false;
        }
        call_sites.iter().all(|&rva| {
            let next_rip = base_addr + rva + 5;
            within_rel32(next_rip, candidate).is_some()
                && within_rel32(next_rip, candidate + total_stub_bytes).is_some()
        })
    };

    let try_alloc = |candidate: usize| -> *mut u8 {
        if !in_range(candidate) {
            return null_mut();
        }

        let ptr = unsafe {
            VirtualAlloc(
                Some(candidate as *const c_void),
                0x1000,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        }
        .cast::<u8>();

        if !ptr.is_null() && in_range(ptr as usize) {
            ptr
        } else {
            null_mut()
        }
    };

    const GRANULARITY: usize = 0x10000;
    const IMAGE_SPAN_HINT: usize = 0x0800_0000;

    for step in 1usize..=0x7000 {
        if let Some(above) = base_addr.checked_add(IMAGE_SPAN_HINT + step * GRANULARITY) {
            let p = try_alloc(above);

            if !p.is_null() {
                return p;
            }
        }

        if let Some(below) = base_addr.checked_sub(step * GRANULARITY) {
            let p = try_alloc(below);

            if !p.is_null() {
                return p;
            }
        }
    }

    null_mut()
}

/// Writes an x86-64 `jmp qword ptr [rip + 0]; <target>` stub at `stub_ptr`
///
/// # Safety
/// `stub_ptr` must be writable for at least `TRAMPOLINE_STUB_SIZE` bytes
pub unsafe fn write_abs_jmp_stub(stub_ptr: *mut u8, target: *const c_void) {
    let mut stub = [0u8; TRAMPOLINE_STUB_SIZE];
    stub[..6].copy_from_slice(&[0xff, 0x25, 0x00, 0x00, 0x00, 0x00]);
    stub[6..14].copy_from_slice(&(target as usize as u64).to_le_bytes());
    unsafe { ptr::copy_nonoverlapping(stub.as_ptr(), stub_ptr, TRAMPOLINE_STUB_SIZE) };
}

/// Flushes the instruction cache for a trampoline page and marks it `PAGE_EXECUTE_READ`
///
/// # Safety
/// `page` must be a 4 KiB page allocated by `alloc_near_trampoline`
pub unsafe fn finalize_trampoline(page: *mut u8) {
    unsafe {
        let _ = FlushInstructionCache(GetCurrentProcess(), Some(page.cast()), 0x1000);
        let mut old_protect = PAGE_PROTECTION_FLAGS(0);
        let _ = VirtualProtect(page.cast(), 0x1000, PAGE_EXECUTE_READ, &mut old_protect);
    }
}

/// Verifies a 5-byte `call rel32` at `call_site` and redirects it to `stub_ptr`
///
/// # Safety
/// `call_site` must point to a valid 5-byte `call rel32` instruction
pub unsafe fn patch_call_rel32(
    call_site: *mut u8,
    expected: &[u8; 5],
    stub_ptr: *const u8,
) -> usize {
    let Some(disp) = within_rel32(call_site as usize + 5, stub_ptr as usize) else {
        return 0;
    };

    let mut replacement = [0xe8u8; 5];
    replacement[1..5].copy_from_slice(&disp.to_le_bytes());
    unsafe { patch_bytes(call_site, expected, &replacement) }
}

/// Locates an imported symbol in the main executable's IAT for `target_dll` and replaces it
/// with `replacement`, returning `(iat_slot, original_ptr)` on success
///
/// # Safety
/// Must only be called when the main executable PE headers are intact in memory
pub unsafe fn hook_main_exe_iat(
    target_dll: &[u8],
    symbol_name: &[u8],
    replacement: *mut c_void,
) -> Option<(*mut *mut c_void, *mut c_void)> {
    let Ok(module) = (unsafe { GetModuleHandleA(PCSTR::null()) }) else {
        return None;
    };
    let exe = module.0.cast::<u8>();

    let dos = unsafe { &*exe.cast::<IMAGE_DOS_HEADER>() };
    if dos.e_magic != IMAGE_DOS_SIGNATURE {
        return None;
    }

    let nt = unsafe { &*exe.add(dos.e_lfanew as usize).cast::<IMAGE_NT_HEADERS64>() };
    let import_rva = nt.OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_IMPORT.0 as usize]
        .VirtualAddress as usize;
    if import_rva == 0 {
        return None;
    }

    let mut desc = unsafe { exe.add(import_rva).cast::<IMAGE_IMPORT_DESCRIPTOR>() };
    while unsafe { (*desc).Name } != 0 {
        let dll_name = unsafe { CStr::from_ptr(exe.add((*desc).Name as usize).cast()) }.to_bytes();

        if dll_name.eq_ignore_ascii_case(target_dll) {
            let orig_rva = unsafe { (*desc).Anonymous.OriginalFirstThunk } as usize;
            let mut orig_thunk = unsafe { exe.add(orig_rva).cast::<IMAGE_THUNK_DATA64>() };
            let mut iat_thunk =
                unsafe { exe.add((*desc).FirstThunk as usize).cast::<*mut c_void>() };

            while unsafe { (*orig_thunk).u1.AddressOfData } != 0 {
                let thunk_val = unsafe { (*orig_thunk).u1.AddressOfData };

                if (thunk_val & IMAGE_ORDINAL_FLAG64) == 0 {
                    let import_by_name =
                        unsafe { &*exe.add(thunk_val as usize).cast::<IMAGE_IMPORT_BY_NAME>() };
                    let sym =
                        unsafe { CStr::from_ptr(import_by_name.Name.as_ptr().cast()) }.to_bytes();

                    if sym == symbol_name {
                        let orig = unsafe { *iat_thunk };

                        if unsafe { write_ptr(iat_thunk, replacement) } {
                            return Some((iat_thunk, orig));
                        }
                        return None;
                    }
                }

                orig_thunk = unsafe { orig_thunk.add(1) };
                iat_thunk = unsafe { iat_thunk.add(1) };
            }
        }

        desc = unsafe { desc.add(1) };
    }

    None
}
