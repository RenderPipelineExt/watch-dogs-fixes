//! Mouse-look acceleration removal
//!
//! The game squares mouse look speed before turning the camera, so moving the mouse twice as fast
//! turns the camera four times as fast. Slow movements end up sluggish and choppy while fast flicks
//! feel fine. This fix skips that curve and passes mouse look straight through, so the camera turns
//! exactly as much as the mouse moves. Controller input keeps its normal stick curve
//!
//! The camera look shaper (`0x1049a60`) branches on `cam+0x100` (mouse active). On the mouse branch
//! it calls `0x437af0` (length clamp after `/0.92`, then `length^2.0`) or `0x437bf0` (`length^2.0`)
//! on the `{pitch, yaw}` vector at `rsp+0x30`, then copies it back to the camera. The patch replaces
//! the first instruction of the curve selection with a jump to the shared epilogue at `0x1049b13`,
//! which releases the held reference and writes the untouched vector back
//!
//! | RVA         | Original                                | Patched                               |
//! |-------------|-----------------------------------------|---------------------------------------|
//! | `0x1049ac4` | `48 8d 4c 24 38` `lea rcx, [rsp+0x38]`  | `eb 4d 90 90 90` `jmp 0x1049b13; nop ×3` |

use crate::mem::patch_bytes;

const RVA_MOUSE_LOOK_POWER_CURVE: usize = 0x0104_9ac4;
const TOTAL_PATCHES: usize = 1;

/// Makes the mouse look branch bypass the squared response curve. Returns `(applied, total)`
///
/// # Safety
/// `base` must be the base address of the unpacked `Disrupt_b64.dll` module
pub unsafe fn apply(base: *mut u8) -> (usize, usize) {
    //   0x1049ac4: lea rcx, [rsp+0x38] (48 8d 4c 24 38) -> jmp 0x1049b13; nop ×3 (eb 4d 90 90 90)
    let applied = unsafe {
        patch_bytes(
            base.add(RVA_MOUSE_LOOK_POWER_CURVE),
            &[0x48, 0x8d, 0x4c, 0x24, 0x38],
            &[0xeb, 0x4d, 0x90, 0x90, 0x90],
        )
    };

    (applied, TOTAL_PATCHES)
}
