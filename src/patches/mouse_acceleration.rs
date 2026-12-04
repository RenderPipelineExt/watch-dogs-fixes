//! Mouse-look acceleration removal
//!
//! The game squares mouse look speed before turning the camera, so moving the mouse twice as fast
//! turns the camera four times as fast. Slow movements end up sluggish and choppy while fast flicks
//! feel fine. This fix skips that curve and passes mouse look straight through, so the camera turns
//! exactly as much as the mouse moves. Controller input keeps its normal stick curve
//!
//! The camera look shaper (2014: `0x1049a60`) branches on `cam+0x100` (mouse active). On the mouse
//! branch it calls `0x437af0` (length clamp after `/0.92`, then `length^2.0`) or `0x437bf0`
//! (`length^2.0`) on the `{pitch, yaw}` vector at `rsp+0x30`, then copies it back to the camera.
//! The patch replaces the first instruction of the curve selection with a jump to the shared
//! epilogue (2014: `0x1049b13`), which releases the held reference and writes the untouched vector
//! back. The function is byte-identical in the 2019 rebuild, only moved, so the jump is the same
//!
//! | RVA 2014    | RVA 2019    | Original                                | Patched                               |
//! |-------------|-------------|-----------------------------------------|---------------------------------------|
//! | `0x1049ac4` | `0x173ce24` | `48 8d 4c 24 38` `lea rcx, [rsp+0x38]`  | `eb 4d 90 90 90` `jmp +0x4f; nop ×3`  |

use crate::{game_build::GameBuild, mem::patch_bytes};

const TOTAL_PATCHES: usize = 1;

/// Makes the mouse look branch bypass the squared response curve. Returns `(applied, total)`
///
/// # Safety
/// `base` must be the base address of the unpacked `Disrupt_b64.dll` module matching `build`
pub unsafe fn apply(base: *mut u8, build: GameBuild) -> (usize, usize) {
    let power_curve_rva = match build {
        GameBuild::Release2014 => 0x0104_9ac4,
        GameBuild::Rebuild2019 => 0x0173_ce24,
    };

    //   lea rcx, [rsp+0x38] (48 8d 4c 24 38) -> jmp epilogue; nop ×3 (eb 4d 90 90 90)
    let applied = unsafe {
        patch_bytes(
            base.add(power_curve_rva),
            &[0x48, 0x8d, 0x4c, 0x24, 0x38],
            &[0xeb, 0x4d, 0x90, 0x90, 0x90],
            &format!("mouse look squared curve (RVA {power_curve_rva:#x})"),
        )
    };

    (applied, TOTAL_PATCHES)
}
