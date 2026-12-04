//! Intro video, legal screen, title logo, and Press Any Key skip patch.
//!
//! Byte patches (RVAs in the unpacked `Disrupt_b64.dll`, 2014 release / 2019 rebuild). The
//! surrounding code is identical in both builds, so jump displacements match; the movie calls
//! differ only in their `rel32` to the movie player (2014: `0x4fde00`, 2019: `0x512020`):
//!
//! | RVA 2014   | RVA 2019   | Original                                  | Patched                         |
//! |------------|------------|-------------------------------------------|---------------------------------|
//! | `0xec716a` | `0xdfe69a` | `0f 84 d2 00 00 00` `je +0xd8`            | `e9 d3 00 00 00 90` `jmp +0xd8; nop` |
//! | `0xeb1a54` | `0xd9a234` | `76 10` `jbe +0x12`                       | `90 90` `nop; nop`              |
//! | `0xdc1985` | `0xf15d95` | `e8 76 c4 73 ff` / `e8 86 c2 5f ff` `call movie_player` | `90 ×5` `nop` ×5  |
//! | `0xd6b118` | `0xdf390c` | `e8 e3 2c 79 ff` / `e8 0f e7 71 ff` `call movie_player` | `90 ×5` `nop` ×5  |
//!
//! Plus a vtable hook: the `MenuStartPage::Update` slot (2014: `0x2e80820` holding `0xdd5cc0`,
//! 2019: `0x3002530` holding `0xfbec40`) is pointed at [`hooked_start_page_update`], which calls
//! the original and then invokes `MenuStartPage::Continue` (2014: `0xdcd960`, 2019: `0xf75b10`)
//! once the page UI and the profile manager (global pointer, 2014: `0x3a42190`, 2019:
//! `0x3b78658`) are ready. It sets
//! the page's own "continued" flag (`+0xd1`) first, and backs off if the game already set it, so a
//! key press at the same moment can't continue the page twice (which queued the main menu twice
//! and left it ignoring all input)
//!
//! The start page's own 1.5-second delay (`jbe` at 2014: `0xdd5cea`, 2019: `0xfbec6a`) is deliberately left intact: the page
//! sets up its input context and UI behind that delay, and skipping it let the main menu open half
//! initialized, so pressing Continue right away locked all keyboard, mouse, and controller input

use std::{
    ffi::{CStr, c_char, c_void},
    mem::transmute,
    ptr::{self, null_mut},
    sync::atomic::{AtomicBool, AtomicPtr, Ordering},
};

use crate::{
    game_build::GameBuild,
    mem::{debug_log, patch_bytes, write_ptr},
};

const OFFSET_STARTPAGE_UI_READY: usize = 0xd0;
const OFFSET_STARTPAGE_CONTINUED: usize = 0xd1;
const OFFSET_MANAGER_READY: usize = 0x1c1;

const NO_INTRO_ARG: &[u8] = b"-noIntroVideo";

const TOTAL_PATCHES: usize = 5;

type StartPageUpdateFn = unsafe extern "system" fn(*mut c_void);
type StartPageContinueFn = unsafe extern "system" fn(*mut c_void, u64);

static CONTINUE_FN: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static PROFILE_MANAGER_PTR: AtomicPtr<*mut u8> = AtomicPtr::new(null_mut());
static VTABLE_SLOT: AtomicPtr<*mut c_void> = AtomicPtr::new(null_mut());
static ORIG_UPDATE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static DID_CONTINUE: AtomicBool = AtomicBool::new(false);
static LOGGED_FIRST_UPDATE: AtomicBool = AtomicBool::new(false);

struct Addresses {
    play_video_intro_je: usize,
    legal_wait_jbe: usize,
    logo_call_1: usize,
    logo_call_1_bytes: [u8; 5],
    logo_call_2: usize,
    logo_call_2_bytes: [u8; 5],
    startpage_update_vt: usize,
    startpage_update_fn: usize,
    startpage_continue_fn: usize,
    profile_manager_ptr: usize,
}

impl Addresses {
    fn for_build(build: GameBuild) -> &'static Self {
        match build {
            GameBuild::Release2014 => &Self {
                play_video_intro_je: 0x00ec_716a,
                legal_wait_jbe: 0x00eb_1a54,
                logo_call_1: 0x00dc_1985,
                logo_call_1_bytes: [0xe8, 0x76, 0xc4, 0x73, 0xff],
                logo_call_2: 0x00d6_b118,
                logo_call_2_bytes: [0xe8, 0xe3, 0x2c, 0x79, 0xff],
                startpage_update_vt: 0x02e8_0820,
                startpage_update_fn: 0x00dd_5cc0,
                startpage_continue_fn: 0x00dc_d960,
                profile_manager_ptr: 0x03a4_2190,
            },
            GameBuild::Rebuild2019 => &Self {
                play_video_intro_je: 0x00df_e69a,
                legal_wait_jbe: 0x00d9_a234,
                logo_call_1: 0x00f1_5d95,
                logo_call_1_bytes: [0xe8, 0x86, 0xc2, 0x5f, 0xff],
                logo_call_2: 0x00df_390c,
                logo_call_2_bytes: [0xe8, 0x0f, 0xe7, 0x71, 0xff],
                startpage_update_vt: 0x0300_2530,
                startpage_update_fn: 0x00fb_ec40,
                startpage_continue_fn: 0x00f7_5b10,
                profile_manager_ptr: 0x03b7_8658,
            },
        }
    }
}

unsafe extern "system" fn hooked_start_page_update(this: *mut c_void) {
    let orig = ORIG_UPDATE.load(Ordering::Acquire);
    if !orig.is_null() {
        let orig_fn: StartPageUpdateFn = unsafe { transmute(orig) };
        unsafe { orig_fn(this) };
    }

    if DID_CONTINUE.load(Ordering::Acquire) || this.is_null() {
        return;
    }

    if !LOGGED_FIRST_UPDATE.swap(true, Ordering::Relaxed) {
        debug_log("Press Any Key screen reached, waiting for it to be ready");
    }

    let continue_ptr = CONTINUE_FN.load(Ordering::Acquire);
    let manager_ptr = PROFILE_MANAGER_PTR.load(Ordering::Acquire);
    if continue_ptr.is_null() || manager_ptr.is_null() {
        return;
    }

    // Wait until MenuStartPage UI is initialized and the profile manager reports ready
    let ui_ready = unsafe { ptr::read_volatile(this.cast::<u8>().add(OFFSET_STARTPAGE_UI_READY)) };
    if ui_ready == 0 {
        return;
    }

    let manager = unsafe { ptr::read_volatile(manager_ptr) };
    if manager.is_null() || unsafe { ptr::read_volatile(manager.add(OFFSET_MANAGER_READY)) } == 0 {
        return;
    }

    let continued = unsafe { this.cast::<u8>().add(OFFSET_STARTPAGE_CONTINUED) };
    if unsafe { ptr::read_volatile(continued) } != 0 {
        unsafe { finish_auto_continue(orig) };
        debug_log("Press Any Key already handled natively, skipping auto-continue");
        return;
    }

    unsafe { finish_auto_continue(orig) };
    unsafe { ptr::write_volatile(continued, 1) };

    debug_log("Auto-continuing past Press Any Key to Main Menu");

    let continue_fn: StartPageContinueFn = unsafe { transmute(continue_ptr) };
    unsafe { continue_fn(this, 0) };
}

unsafe fn finish_auto_continue(orig: *mut c_void) {
    DID_CONTINUE.store(true, Ordering::Release);

    // Restore original vtable entry so future visits behave natively
    let slot = VTABLE_SLOT.load(Ordering::Acquire);
    if !slot.is_null() && !orig.is_null() {
        unsafe { write_ptr(slot, orig) };
    }
}

/// Applies all 5 intro-skip memory patches and the `MenuStartPage::Update` vtable hook
/// Returns `(applied, total)`.
///
/// # Safety
/// `base` must be the base address of the unpacked `Disrupt_b64.dll` module matching `build`
pub unsafe fn apply(base: *mut u8, build: GameBuild) -> (usize, usize) {
    let addrs = Addresses::for_build(build);
    unsafe {
        CONTINUE_FN.store(
            base.add(addrs.startpage_continue_fn).cast(),
            Ordering::Release,
        );
        PROFILE_MANAGER_PTR.store(
            base.add(addrs.profile_manager_ptr).cast(),
            Ordering::Release,
        );
    }
    let mut count = 0usize;

    // Skip Ubisoft dot-cloud intro video: the intro-playback guard always takes the "skip" branch
    //   je +0xd8 (0f 84 d2 00 00 00) -> jmp +0xd8; nop (e9 d3 00 00 00 90)
    count += unsafe {
        patch_bytes(
            base.add(addrs.play_video_intro_je),
            &[0x0f, 0x84, 0xd2, 0x00, 0x00, 0x00],
            &[0xe9, 0xd3, 0x00, 0x00, 0x00, 0x90],
            &format!("intro video (RVA {:#x})", addrs.play_video_intro_je),
        )
    };

    // Skip 3-second legal/epilepsy screen timer: `comiss elapsed, 3.0` no longer skips the
    // advance call right after it, so the screen advances on its first update
    //   jbe +0x12 (76 10) -> nop; nop (90 90)
    count += unsafe {
        patch_bytes(
            base.add(addrs.legal_wait_jbe),
            &[0x76, 0x10],
            &[0x90, 0x90],
            &format!("legal screen timer (RVA {:#x})", addrs.legal_wait_jbe),
        )
    };

    // Skip Watch Dogs title logo movie calls: both call sites of the movie player are removed
    //   call movie_player (e8 <rel32>) -> nop ×5
    count += unsafe {
        patch_bytes(
            base.add(addrs.logo_call_1),
            &addrs.logo_call_1_bytes,
            &[0x90; 5],
            &format!("title logo movie 1 (RVA {:#x})", addrs.logo_call_1),
        )
    };
    count += unsafe {
        patch_bytes(
            base.add(addrs.logo_call_2),
            &addrs.logo_call_2_bytes,
            &[0x90; 5],
            &format!("title logo movie 2 (RVA {:#x})", addrs.logo_call_2),
        )
    };

    // VTable hook MenuStartPage::Update to auto-advance to Main Menu
    //   [vtable slot]: MenuStartPage::Update -> hooked_start_page_update
    let vt_slot = unsafe { base.add(addrs.startpage_update_vt).cast::<*mut c_void>() };
    let expected_fn = unsafe { base.add(addrs.startpage_update_fn).cast::<c_void>() };
    let current_fn = unsafe { ptr::read(vt_slot) };
    if current_fn != expected_fn {
        debug_log(&format!(
            "  [FAIL] Press Any Key auto-continue: vtable slot holds {current_fn:p}, expected {expected_fn:p}"
        ));
    } else {
        VTABLE_SLOT.store(vt_slot, Ordering::Release);
        ORIG_UPDATE.store(expected_fn, Ordering::Release);
        if unsafe { write_ptr(vt_slot, hooked_start_page_update as *mut c_void) } {
            count += 1;
            debug_log(&format!(
                "  [ ok ] Press Any Key auto-continue (vtable RVA {:#x})",
                addrs.startpage_update_vt
            ));
        } else {
            debug_log("  [FAIL] Press Any Key auto-continue: could not write vtable slot");
        }
    }

    (count, TOTAL_PATCHES)
}

/// Appends Watch Dogs's native `-noIntroVideo` flag to `command_line` if not already present,
/// writing into `storage` when allocation is needed
///
/// # Safety
/// If `command_line` is non-null, it must point to a valid NUL-terminated C string
pub unsafe fn append_no_intro_arg(
    command_line: *const c_char,
    storage: &mut Vec<u8>,
) -> *const c_char {
    if command_line.is_null() {
        return c"-noIntroVideo".as_ptr();
    }

    let existing = unsafe { CStr::from_ptr(command_line) }.to_bytes();
    if existing.is_empty() {
        c"-noIntroVideo".as_ptr()
    } else if existing
        .windows(NO_INTRO_ARG.len())
        .any(|w| w == NO_INTRO_ARG)
    {
        command_line
    } else {
        storage.clear();
        storage.extend_from_slice(existing);
        storage.push(b' ');
        storage.extend_from_slice(NO_INTRO_ARG);
        storage.push(0);
        storage.as_ptr().cast()
    }
}
