//! Individual gameplay and quality-of-life patches for `Disrupt_b64.dll`

pub mod cloth_physics;
pub mod mouse_acceleration;
pub mod skip_intro;

use crate::{config::Config, game_build::GameBuild, mem::debug_log};

/// Applies all enabled patches to the unpacked `Disrupt_b64.dll` module
///
/// # Safety
/// `base` must be the base address of the unpacked `Disrupt_b64.dll` module
pub unsafe fn apply_all(base: *mut u8, cfg: Config) {
    let build = match unsafe { GameBuild::detect(base) } {
        Ok(build) => build,
        Err(err) => {
            debug_log(&format!("ERROR: {err}, no patches applied"));
            return;
        }
    };
    debug_log(&format!("Detected Disrupt_b64.dll {build} at {base:p}"));

    let mut applied_total = 0usize;
    let mut expected_total = 0usize;

    if cfg.skip_intro {
        let (applied, total) = unsafe { skip_intro::apply(base, build) };

        applied_total += applied;
        expected_total += total;

        debug_log(&format!("skip_intro: applied {applied}/{total} patches"));
    } else {
        debug_log("skip_intro: disabled via config");
    }

    if cfg.cloth_physics_fix {
        let (applied, total) = unsafe { cloth_physics::apply(base, build) };

        applied_total += applied;
        expected_total += total;

        debug_log(&format!(
            "cloth_physics_fix: applied {applied}/{total} patches"
        ));
    } else {
        debug_log("cloth_physics_fix: disabled via config");
    }

    if cfg.mouse_acceleration_fix {
        let (applied, total) = unsafe { mouse_acceleration::apply(base, build) };

        applied_total += applied;
        expected_total += total;

        debug_log(&format!(
            "mouse_acceleration_fix: applied {applied}/{total} patches"
        ));
    } else {
        debug_log("mouse_acceleration_fix: disabled via config");
    }

    debug_log(&format!(
        "Total: applied {applied_total}/{expected_total} enabled patches cleanly"
    ));
}
