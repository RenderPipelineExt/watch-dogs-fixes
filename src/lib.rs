//! Watch Dogs (2014) - `dinput8.dll` proxy & modular fixes loader (`watch-dogs-fixes`)

#![allow(non_snake_case)]

mod config;
mod dinput8;
mod game_build;
mod mem;
mod patches;

use std::{
    ffi::{CStr, c_char, c_uint, c_void},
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
const LOG_FILENAME: &str = "watch-dogs-fixes.log";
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

    mem::debug_log("RunGame reached, applying patches");
    if !command_line.is_null() {
        let cmd = unsafe { CStr::from_ptr(command_line) }.to_string_lossy();
        mem::debug_log(&format!("Command line: \"{cmd}\""));
    }

    let self_module = HMODULE(SELF_MODULE.load(Ordering::Acquire));
    let cfg = config::load(self_module);

    match unsafe { GetModuleHandleA(s!("Disrupt_b64.dll")) } {
        Ok(module) => unsafe { patches::apply_all(module.0.cast::<u8>(), cfg) },
        Err(err) => mem::debug_log(&format!(
            "Disrupt_b64.dll not loaded ({err}), no patches applied"
        )),
    }

    let mut owned_cmd = Vec::new();
    let final_cmd = if cfg.skip_intro {
        unsafe { patches::skip_intro::append_no_intro_arg(command_line, &mut owned_cmd) }
    } else {
        command_line
    };
    if !final_cmd.is_null() && final_cmd != command_line {
        let cmd = unsafe { CStr::from_ptr(final_cmd) }.to_string_lossy();
        mem::debug_log(&format!("Starting game with command line: \"{cmd}\""));
    }
    mem::debug_log("Handing control to the game");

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

        if let Some(log_path) = config::sibling_path(instance, LOG_FILENAME) {
            let _ = mem::open_log_file(&log_path);
        }
        log_module_path("Proxy", Some(instance));
        log_module_path("Executable", None);

        unsafe {
            match mem::capture_nt_protect() {
                Ok(()) => mem::debug_log("Captured NtProtectVirtualMemory syscall stub"),
                Err(err) => mem::debug_log(&format!(
                    "WARNING: could not capture NtProtectVirtualMemory ({err}), patches on VMProtect builds will fail"
                )),
            }

            let _ = DisableThreadLibraryCalls(instance);

            match dinput8::load_real() {
                Ok(()) => mem::debug_log("System dinput8.dll loaded"),
                Err(err) => mem::debug_log(&format!("ERROR: {err}")),
            }

            match mem::hook_main_exe_iat(
                DISRUPT_DLL_NAME,
                RUN_GAME_SYMBOL,
                hooked_run_game as *mut c_void,
            ) {
                Ok((slot, orig)) => {
                    IAT_SLOT.store(slot, Ordering::Release);
                    ORIG_RUN_GAME.store(orig, Ordering::Release);
                    mem::debug_log("Hooked RunGame import, waiting for the game to start");
                }
                Err(err) => mem::debug_log(&format!(
                    "ERROR: could not hook RunGame ({err}), no patches will be applied"
                )),
            }
        }
    }

    BOOL(1)
}

fn log_module_path(what: &str, module: Option<HMODULE>) {
    match config::module_path(module) {
        Some(path) => mem::debug_log(&format!("{what}: {}", path.display())),
        None => mem::debug_log(&format!("{what}: <unknown path>")),
    }
}
