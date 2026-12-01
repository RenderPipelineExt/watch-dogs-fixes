//! Watch Dogs (2014) - `dinput8.dll` proxy & modular fixes loader (`watch-dogs-fixes`)

#![allow(non_snake_case)]

mod config;
mod dinput8;
mod mem;
mod patches;

use std::{
    ffi::{c_char, c_uint, c_void},
    mem::transmute,
    ptr::null_mut,
    sync::atomic::{AtomicPtr, Ordering},
};

use windows::{
    Win32::{
        Foundation::{HINSTANCE, HMODULE},
        System::{
            LibraryLoader::{DisableThreadLibraryCalls, GetModuleHandleA},
            SystemServices::DLL_PROCESS_ATTACH,
        },
    },
    core::{BOOL, s},
};

type RunGameFn = unsafe extern "C" fn(HINSTANCE, *const c_char, c_uint) -> BOOL;

const DISRUPT_DLL_NAME: &[u8] = b"Disrupt_b64.dll";
const RUN_GAME_SYMBOL: &[u8] = b"?RunGame@@YA_NPEAUHINSTANCE__@@PEBDI@Z";

static SELF_MODULE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static ORIG_RUN_GAME: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static IAT_SLOT: AtomicPtr<*mut c_void> = AtomicPtr::new(null_mut());

unsafe extern "C" fn hooked_run_game(
    instance: HINSTANCE,
    command_line: *const c_char,
    show_cmd: c_uint,
) -> BOOL {
    let orig = ORIG_RUN_GAME.load(Ordering::Acquire);
    if orig.is_null() {
        return BOOL(0);
    }

    // Restore watch_dogs.exe IAT slot immediately
    let slot = IAT_SLOT.load(Ordering::Acquire);
    if !slot.is_null() {
        unsafe { mem::write_ptr(slot, orig) };
    }

    let cfg = config::load(HMODULE(SELF_MODULE.load(Ordering::Acquire)));

    if let Ok(module) = unsafe { GetModuleHandleA(s!("Disrupt_b64.dll")) } {
        unsafe { patches::apply_all(module.0.cast::<u8>(), cfg) };
    }

    let mut owned_cmd = Vec::new();
    let final_cmd = if cfg.skip_intro {
        unsafe { patches::skip_intro::append_no_intro_arg(command_line, &mut owned_cmd) }
    } else {
        command_line
    };

    let orig_fn: RunGameFn = unsafe { transmute(orig) };
    unsafe { orig_fn(instance, final_cmd, show_cmd) }
}

/// # Safety
/// Invoked by the Windows loader according to the `DllMain` contract
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(
    instance: HMODULE,
    reason: u32,
    _reserved: *mut c_void,
) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        SELF_MODULE.store(instance.0, Ordering::Release);

        unsafe {
            let _ = DisableThreadLibraryCalls(instance);

            dinput8::load_real();

            if let Some((slot, orig)) = mem::hook_main_exe_iat(
                DISRUPT_DLL_NAME,
                RUN_GAME_SYMBOL,
                hooked_run_game as *mut c_void,
            ) {
                IAT_SLOT.store(slot, Ordering::Release);
                ORIG_RUN_GAME.store(orig, Ordering::Release);
            }
        }
    }

    BOOL(1)
}
