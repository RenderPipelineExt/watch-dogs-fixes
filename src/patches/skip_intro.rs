//! Intro video, legal screen, title logo, and Press Any Key skip patch.
//!
//! Byte patches (RVAs in the unpacked `Disrupt_b64.dll`):
//!
//! | RVA        | Original                                  | Patched                         |
//! |------------|-------------------------------------------|---------------------------------|
//! | `0xec716a` | `0f 84 d2 00 00 00` `je 0xec7242`         | `e9 d3 00 00 00 90` `jmp 0xec7242; nop` |
//! | `0xeb1a54` | `76 10` `jbe 0xeb1a66`                    | `90 90` `nop; nop`              |
//! | `0xdc1985` | `e8 76 c4 73 ff` `call 0x4fde00`          | `90 ×5` `nop` ×5                |
//! | `0xd6b118` | `e8 e3 2c 79 ff` `call 0x4fde00`          | `90 ×5` `nop` ×5                |
//!
//! Plus a vtable hook: the `MenuStartPage::Update` slot at `0x2e80820` (originally `0xdd5cc0`)
//! is pointed at [`hooked_start_page_update`], which calls the original and then invokes
//! `MenuStartPage::Continue` (`0xdcd960`) once the page UI and profile manager are ready. It sets
//! the page's own "continued" flag (`+0xd1`) first, and backs off if the game already set it, so a
//! key press at the same moment can't continue the page twice (which queued the main menu twice
//! and left it ignoring all input)
//!
//! The start page's own 1.5-second delay (`jbe` at `0xdd5cea`) is deliberately left intact: the page
//! sets up its input context and UI behind that delay, and skipping it let the main menu open half
//! initialized, so pressing Continue right away locked all keyboard, mouse, and controller input

use std::{
    ffi::{CStr, c_char, c_void},
    mem::transmute,
    ptr::{self, null_mut},
    sync::atomic::{AtomicBool, AtomicPtr, Ordering},
};

use crate::mem::{debug_log, patch_bytes, write_ptr};

// Disrupt_b64.dll RVAs (Watch Dogs 1 PC)
const RVA_PLAY_VIDEO_INTRO_JE: usize = 0x00ec_716a;
const RVA_LEGAL_WAIT_JBE: usize = 0x00eb_1a54;
const RVA_LOGO_CALL_1: usize = 0x00dc_1985;
const RVA_LOGO_CALL_2: usize = 0x00d6_b118;
const RVA_STARTPAGE_UPDATE_VT: usize = 0x02e8_0820;
const RVA_STARTPAGE_UPDATE_FN: usize = 0x00dd_5cc0;
const RVA_STARTPAGE_CONTINUE_FN: usize = 0x00dc_d960;
const RVA_GET_MANAGER_FN: usize = 0x00e0_aad0;

const OFFSET_STARTPAGE_UI_READY: usize = 0xd0;
const OFFSET_STARTPAGE_CONTINUED: usize = 0xd1;
const OFFSET_MANAGER_READY: usize = 0x1c1;

const NO_INTRO_ARG: &[u8] = b"-noIntroVideo";

const TOTAL_PATCHES: usize = 5;

type StartPageUpdateFn = unsafe extern "system" fn(*mut c_void);
type StartPageContinueFn = unsafe extern "system" fn(*mut c_void, u64);
type GetManagerFn = unsafe extern "system" fn() -> *mut u8;

static DISRUPT_BASE: AtomicPtr<u8> = AtomicPtr::new(null_mut());
static VTABLE_SLOT: AtomicPtr<*mut c_void> = AtomicPtr::new(null_mut());
static ORIG_UPDATE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static DID_CONTINUE: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn hooked_start_page_update(this: *mut c_void) {
    let orig = ORIG_UPDATE.load(Ordering::Acquire);
    if !orig.is_null() {
        let orig_fn: StartPageUpdateFn = unsafe { transmute(orig) };
        unsafe { orig_fn(this) };
    }

    if DID_CONTINUE.load(Ordering::Acquire) || this.is_null() {
        return;
    }

    let base = DISRUPT_BASE.load(Ordering::Acquire);
    if base.is_null() {
        return;
    }

    // Wait until MenuStartPage UI is initialized and the profile manager reports ready
    let ui_ready = unsafe { ptr::read_volatile(this.cast::<u8>().add(OFFSET_STARTPAGE_UI_READY)) };
    if ui_ready == 0 {
        return;
    }

    let get_manager: GetManagerFn = unsafe { transmute(base.add(RVA_GET_MANAGER_FN)) };
    let manager = unsafe { get_manager() };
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

    let continue_fn: StartPageContinueFn =
        unsafe { transmute(base.add(RVA_STARTPAGE_CONTINUE_FN)) };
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
/// `base` must be the base address of the unpacked `Disrupt_b64.dll` module
pub unsafe fn apply(base: *mut u8) -> (usize, usize) {
    DISRUPT_BASE.store(base, Ordering::Release);
    let mut count = 0usize;

    // Skip Ubisoft dot-cloud intro video: the intro-playback guard always takes the "skip" branch
    //   0xec716a: je  0xec7242 (0f 84 d2 00 00 00) -> jmp 0xec7242; nop (e9 d3 00 00 00 90)
    count += unsafe {
        patch_bytes(
            base.add(RVA_PLAY_VIDEO_INTRO_JE),
            &[0x0f, 0x84, 0xd2, 0x00, 0x00, 0x00],
            &[0xe9, 0xd3, 0x00, 0x00, 0x00, 0x90],
        )
    };

    // Skip 3-second legal/epilepsy screen timer: `comiss elapsed, 3.0` no longer skips the
    // advance call at 0xeb1a56, so the screen advances on its first update
    //   0xeb1a54: jbe 0xeb1a66 (76 10) -> nop; nop (90 90)
    count += unsafe { patch_bytes(base.add(RVA_LEGAL_WAIT_JBE), &[0x76, 0x10], &[0x90, 0x90]) };

    // Skip Watch Dogs title logo movie calls: both call sites of the movie player are removed
    //   0xdc1985: call 0x4fde00 (e8 76 c4 73 ff) -> nop ×5
    //   0xd6b118: call 0x4fde00 (e8 e3 2c 79 ff) -> nop ×5
    count += unsafe {
        patch_bytes(
            base.add(RVA_LOGO_CALL_1),
            &[0xe8, 0x76, 0xc4, 0x73, 0xff],
            &[0x90; 5],
        )
    };
    count += unsafe {
        patch_bytes(
            base.add(RVA_LOGO_CALL_2),
            &[0xe8, 0xe3, 0x2c, 0x79, 0xff],
            &[0x90; 5],
        )
    };

    // VTable hook MenuStartPage::Update to auto-advance to Main Menu
    //   [0x2e80820]: 0xdd5cc0 (MenuStartPage::Update) -> hooked_start_page_update
    let vt_slot = unsafe { base.add(RVA_STARTPAGE_UPDATE_VT).cast::<*mut c_void>() };
    let expected_fn = unsafe { base.add(RVA_STARTPAGE_UPDATE_FN).cast::<c_void>() };
    if unsafe { ptr::read(vt_slot) } == expected_fn {
        VTABLE_SLOT.store(vt_slot, Ordering::Release);
        ORIG_UPDATE.store(expected_fn, Ordering::Release);
        if unsafe { write_ptr(vt_slot, hooked_start_page_update as *mut c_void) } {
            count += 1;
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
