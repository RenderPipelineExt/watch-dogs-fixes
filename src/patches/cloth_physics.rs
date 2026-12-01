//! High-FPS cloth / coat physics fix for `CSecondaryMotionInstance` / SSM solver
//!
//! Watch Dogs' secondary-motion solver (`CSecondaryMotionInstance::PrepareUpdate` + `StepCloth`)
//! was built for a fixed 30 Hz step (`1/30`s) where spring projections, limit clamping,
//! collision push-outs, and `(pos - prev_pos) / dt` velocity readback are all tuned to 30 Hz
//!
//! Rather than distorting those coupled 30 Hz constraints with tiny `dt` values, this fix:
//! 1. Accumulates real frame time per `CSecondaryMotionInstance` and steps the unmodified vanilla
//!    30 Hz solver once every `step_dt = time_scale / 30` seconds (passing the accumulated `dt`
//!    and previous-tick world transform to `PrepareUpdate` so character velocity and frame deltas
//!    are exact)
//! 2. On intermediate render frames (>30 FPS), smoothly interpolates free particles between the
//!    previous and current 30 Hz local-space poses, moves attached particles with the current
//!    high-FPS animated skeleton while keeping the offset the last 30 Hz step gave them (some
//!    attached jiggle particles rest well away from their anim pose), runs collider push-out
//!    against the current frame's bones (both the cloth's own colliders and, like vanilla, the
//!    character's external collider set such as the hands), re-applies the animation bone
//!    overrides (`0x7ab460`) against the live skeleton, and writes the interpolated cloth bones
//!    back to the skeleton before restoring the exact 30 Hz simulation state
//!
//! The bone overrides matter for poses like hands-in-pockets: the animation pins the pocket flap
//! bones to the body through override records, and vanilla re-applies them on every solver step.
//! Skipping them on intermediate frames let those bones fall back to the raw animation pose there,
//! so the flaps flickered between attached and loose
//!
//! Code patches (RVAs in the unpacked `Disrupt_b64.dll`): both solver call sites are redirected
//! through a near trampoline (`mov rax, imm64; jmp rax` stubs) into the Rust hooks, which call the
//! original functions themselves
//!
//! | RVA        | Original                                           | Patched                     |
//! |------------|----------------------------------------------------|-----------------------------|
//! | `0x559a6b` | `e8 30 2f 1b 00` `call 0x70c9a0` (`PrepareUpdate`) | `call stub → hooked_prepare_update` |
//! | `0x7ac18f` | `e8 fc f9 ff ff` `call 0x7abb90` (`StepCloth`)     | `call stub → hooked_step_cloth`     |

use std::{
    collections::HashMap,
    ffi::c_void,
    mem::transmute,
    ptr::{self, null_mut},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicPtr, AtomicU64, Ordering},
    },
};

use crate::mem::{
    TRAMPOLINE_STUB_SIZE, alloc_near_trampoline, finalize_trampoline, patch_call_rel32,
    write_abs_jmp_stub,
};

// Disrupt_b64.dll RVAs (Watch Dogs 1 PC)
const RVA_GLOBAL_CLOCK_PTR: usize = 0x03a3_b418;
const RVA_CALL_PREPARE_UPDATE: usize = 0x0055_9a6b;
const RVA_PREPARE_UPDATE_FN: usize = 0x0070_c9a0;
const RVA_CALL_STEP_CLOTH: usize = 0x007a_c18f;
const RVA_STEP_CLOTH_FN: usize = 0x007a_bb90;

// Internal StepCloth sub-functions used on interpolation frames
const RVA_UPDATE_SPHERE_COLLIDERS_FN: usize = 0x0072_2820;
const RVA_UPDATE_CAPSULE_COLLIDERS_FN: usize = 0x0072_28f0;
const RVA_UPDATE_BOX_COLLIDERS_FN: usize = 0x0072_2970;
const RVA_COMPUTE_ANIM_POSES_FN: usize = 0x007a_9a70;
const RVA_SOLVE_COLLISIONS_FN: usize = 0x007a_89f0;
const RVA_APPLY_BONE_OVERRIDES_FN: usize = 0x007a_b460;
const RVA_POST_CLOTH_FN: usize = 0x0071_d2f0;
const RVA_POST_CHAIN_FN: usize = 0x0071_da80;
const RVA_POST_JIGGLE_FN: usize = 0x0071_a1d0;
const RVA_BLEND_ANIM_FN: usize = 0x007a_ae60;
const RVA_WRITE_BONES_FN: usize = 0x007a_b8a0;

// CSecondaryMotionInstance offsets
const OFFSET_INST_SIM_CTX: usize = 0x140;
const OFFSET_INST_WORLD_MAT: usize = 0x140; // 4x4 matrix ([f32; 16])
const OFFSET_INST_LOCAL_VEL: usize = 0x210; // vec4 ([f32; 4])
const OFFSET_INST_SIM_DT: usize = 0x270;
const OFFSET_INST_BLEND_ANIM: usize = 0x27c;
const OFFSET_INST_BLEND_TELEPORT: usize = 0x280;
const OFFSET_INST_RESET_FLAG: usize = 0x3f4;

// Global clock & sim_ctx offsets
const OFFSET_CLOCK_TIME_SCALE: usize = 0x70;
const OFFSET_CTX_SIM_DT: usize = 0x130;
const OFFSET_CTX_USE_EXT_COLLIDERS: usize = 0x150;

// Stack-local cloth_obj offsets (inside StepCloth)
const OFFSET_CLOTH_OBJ_TYPE: usize = 0x38;
const OFFSET_CLOTH_PARTICLES_PTR: usize = 0x90;
const OFFSET_CLOTH_PARTICLES_COUNT: usize = 0x98;
const OFFSET_CLOTH_ANIM_POSES_PTR: usize = 0xb0;
const OFFSET_CLOTH_COLLIDERS_BASE: usize = 0x100;

// Particle (stride 0x40) and anim pose (stride 0x50) layouts
const PARTICLE_STRIDE: usize = 0x40;
const OFFSET_PARTICLE_IS_ATTACHED: usize = 0x38;
const ANIM_POSE_STRIDE: usize = 0x50;
const OFFSET_ANIM_POSE_POS: usize = 0x30;

const DT_30HZ: f32 = 1.0 / 30.0;
const MAX_PARTICLES: usize = 4096;
const PRUNE_THRESHOLD: usize = 256;
const PRUNE_MAX_AGE: u64 = 1024;

const TOTAL_PATCHES: usize = 2;

type PrepareUpdateFn = unsafe extern "system" fn(*mut u8, f32, *const c_void, *mut c_void);
type StepClothFn =
    unsafe extern "system" fn(*mut u8, *mut u8, *mut c_void, *mut c_void, *mut c_void);
type UpdateCollidersFn = unsafe extern "system" fn(*mut u8, *mut c_void, *mut c_void);
type ComputeAnimPosesFn = unsafe extern "system" fn(*mut u8, *mut u8, *mut c_void);
type SolveCollisionsFn = unsafe extern "system" fn(*mut u8, *mut u8, u32);
type PostClothFn = unsafe extern "system" fn(*mut u8, *mut u8);
type ApplyBoneOverridesFn = unsafe extern "system" fn(*mut u8, *mut u8, *mut c_void);
type WriteBonesFn = unsafe extern "system" fn(*mut u8, *mut c_void);

#[derive(Clone, Copy)]
struct InstState {
    accum: f32,
    alpha: f32,
    should_step: bool,
    just_reset: bool,
    last_world_mat: [f32; 16],
    last_local_vel: [f32; 4],
    last_gen: u64,
}

#[derive(Default)]
struct PoseCache {
    prev_pos: Vec<[f32; 4]>,
    curr_pos: Vec<[f32; 4]>,
    tick_anim_pos: Vec<[f32; 4]>,
    last_gen: u64,
}

static DISRUPT_BASE: AtomicPtr<u8> = AtomicPtr::new(null_mut());
static ORIG_PREPARE_UPDATE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static ORIG_STEP_CLOTH: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static FRAME_GEN: AtomicU64 = AtomicU64::new(1);
static INST_STATES: OnceLock<Mutex<HashMap<usize, InstState>>> = OnceLock::new();
static POSE_CACHES: OnceLock<Mutex<HashMap<usize, PoseCache>>> = OnceLock::new();

fn inst_states() -> &'static Mutex<HashMap<usize, InstState>> {
    INST_STATES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pose_caches() -> &'static Mutex<HashMap<usize, PoseCache>> {
    POSE_CACHES.get_or_init(|| Mutex::new(HashMap::new()))
}

unsafe fn read_clock_time_scale(base: *const u8) -> f32 {
    let clock = unsafe { ptr::read(base.add(RVA_GLOBAL_CLOCK_PTR).cast::<*const u8>()) };
    if clock.is_null() {
        return 1.0;
    }

    unsafe { ptr::read(clock.add(OFFSET_CLOCK_TIME_SCALE).cast::<f64>()) as f32 }
}

unsafe fn read_world_mat(inst: *const u8) -> [f32; 16] {
    unsafe { ptr::read_unaligned(inst.add(OFFSET_INST_WORLD_MAT).cast::<[f32; 16]>()) }
}

unsafe fn write_world_mat(inst: *mut u8, mat: [f32; 16]) {
    unsafe { ptr::write_unaligned(inst.add(OFFSET_INST_WORLD_MAT).cast::<[f32; 16]>(), mat) };
}

unsafe fn read_local_vel(inst: *const u8) -> [f32; 4] {
    unsafe { ptr::read_unaligned(inst.add(OFFSET_INST_LOCAL_VEL).cast::<[f32; 4]>()) }
}

unsafe fn write_local_vel(inst: *mut u8, vel: [f32; 4]) {
    unsafe { ptr::write_unaligned(inst.add(OFFSET_INST_LOCAL_VEL).cast::<[f32; 4]>(), vel) };
}

unsafe fn read_particle_positions(particles: *const u8, count: usize, out: &mut Vec<[f32; 4]>) {
    out.clear();
    out.reserve(count);

    for i in 0..count {
        let p = unsafe { particles.add(i * PARTICLE_STRIDE).cast::<[f32; 4]>() };

        out.push(unsafe { ptr::read_unaligned(p) });
    }
}

unsafe fn read_anim_positions(anim_poses: *const u8, count: usize, out: &mut Vec<[f32; 4]>) {
    out.clear();
    if anim_poses.is_null() {
        return;
    }
    out.reserve(count);

    for i in 0..count {
        let p = unsafe {
            anim_poses
                .add(i * ANIM_POSE_STRIDE + OFFSET_ANIM_POSE_POS)
                .cast::<[f32; 4]>()
        };

        out.push(unsafe { ptr::read_unaligned(p) });
    }
}

unsafe fn restore_particle_positions(particles: *mut u8, positions: &[[f32; 4]]) {
    for (i, &pos) in positions.iter().enumerate() {
        let p = unsafe { particles.add(i * PARTICLE_STRIDE).cast::<[f32; 4]>() };

        unsafe { ptr::write_unaligned(p, pos) };
    }
}

unsafe fn write_interpolated_positions(
    particles: *mut u8,
    anim_poses: *const u8,
    prev_pos: &[[f32; 4]],
    curr_pos: &[[f32; 4]],
    tick_anim_pos: Option<&[[f32; 4]]>,
    alpha: f32,
) {
    let one_minus = 1.0 - alpha;

    for i in 0..curr_pos.len() {
        let p = unsafe { particles.add(i * PARTICLE_STRIDE) };
        let is_attached =
            unsafe { ptr::read(p.add(OFFSET_PARTICLE_IS_ATTACHED).cast::<u32>()) } != 0;

        let pos = match tick_anim_pos {
            Some(tick_anim)
                if is_attached && !anim_poses.is_null() && tick_anim.len() == curr_pos.len() =>
            {
                let anim = unsafe {
                    ptr::read_unaligned(
                        anim_poses
                            .add(i * ANIM_POSE_STRIDE + OFFSET_ANIM_POSE_POS)
                            .cast::<[f32; 4]>(),
                    )
                };
                let curr = curr_pos[i];
                let tick = tick_anim[i];

                [
                    anim[0] + curr[0] - tick[0],
                    anim[1] + curr[1] - tick[1],
                    anim[2] + curr[2] - tick[2],
                    1.0,
                ]
            }
            _ if is_attached => curr_pos[i],
            _ => {
                let a = prev_pos[i];
                let b = curr_pos[i];

                [
                    a[0] * one_minus + b[0] * alpha,
                    a[1] * one_minus + b[1] * alpha,
                    a[2] * one_minus + b[2] * alpha,
                    1.0,
                ]
            }
        };

        unsafe { ptr::write_unaligned(p.cast::<[f32; 4]>(), pos) };
    }
}

unsafe fn solve_all_collisions(
    base: *const u8,
    cloth_obj: *mut u8,
    sim_ctx: *const u8,
    colliders: *mut c_void,
    particles: *mut u8,
    count: usize,
) {
    let solve_collisions: SolveCollisionsFn =
        unsafe { transmute(base.add(RVA_SOLVE_COLLISIONS_FN)) };
    let use_ext_colliders = unsafe { ptr::read(sim_ctx.add(OFFSET_CTX_USE_EXT_COLLIDERS)) } != 0;

    unsafe {
        solve_collisions(
            cloth_obj.add(OFFSET_CLOTH_COLLIDERS_BASE),
            particles,
            count as u32,
        );
    }

    if use_ext_colliders && !colliders.is_null() {
        unsafe { solve_collisions(colliders.cast(), particles, count as u32) };
    }
}

unsafe fn run_bone_writeback(
    base: *const u8,
    cloth_obj: *mut u8,
    sim_ctx: *mut u8,
    bones: *mut c_void,
) {
    let obj_type = unsafe { ptr::read(cloth_obj.add(OFFSET_CLOTH_OBJ_TYPE).cast::<u32>()) };
    let post_rva = match obj_type {
        0 => Some(RVA_POST_CLOTH_FN),
        1 => Some(RVA_POST_CHAIN_FN),
        2 => Some(RVA_POST_JIGGLE_FN),
        _ => None,
    };

    if let Some(rva) = post_rva {
        let post_fn: PostClothFn = unsafe { transmute(base.add(rva)) };
        unsafe { post_fn(cloth_obj, sim_ctx) };
    }

    let blend_fn: PostClothFn = unsafe { transmute(base.add(RVA_BLEND_ANIM_FN)) };
    unsafe { blend_fn(cloth_obj, sim_ctx) };

    let write_bones: WriteBonesFn = unsafe { transmute(base.add(RVA_WRITE_BONES_FN)) };
    unsafe { write_bones(cloth_obj, bones) };
}

unsafe fn update_frame_colliders_and_anim(
    base: *const u8,
    cloth_obj: *mut u8,
    sim_ctx: *mut u8,
    bones: *mut c_void,
    ext_colliders: *mut c_void,
) {
    let update_spheres: UpdateCollidersFn =
        unsafe { transmute(base.add(RVA_UPDATE_SPHERE_COLLIDERS_FN)) };
    let update_capsules: UpdateCollidersFn =
        unsafe { transmute(base.add(RVA_UPDATE_CAPSULE_COLLIDERS_FN)) };
    let update_boxes: UpdateCollidersFn =
        unsafe { transmute(base.add(RVA_UPDATE_BOX_COLLIDERS_FN)) };
    let compute_anim: ComputeAnimPosesFn =
        unsafe { transmute(base.add(RVA_COMPUTE_ANIM_POSES_FN)) };

    unsafe {
        update_spheres(
            cloth_obj.add(OFFSET_CLOTH_COLLIDERS_BASE),
            bones,
            ext_colliders,
        );
        update_capsules(
            cloth_obj.add(OFFSET_CLOTH_COLLIDERS_BASE + 0x10),
            bones,
            ext_colliders,
        );
        update_capsules(
            cloth_obj.add(OFFSET_CLOTH_COLLIDERS_BASE + 0x20),
            bones,
            ext_colliders,
        );
        update_boxes(
            cloth_obj.add(OFFSET_CLOTH_COLLIDERS_BASE + 0x30),
            bones,
            ext_colliders,
        );
        compute_anim(cloth_obj, sim_ctx, bones);
    }
}

unsafe extern "system" fn hooked_prepare_update(
    inst: *mut u8,
    real_dt: f32,
    blend_params: *const c_void,
    collider_comp: *mut c_void,
) {
    let orig = ORIG_PREPARE_UPDATE.load(Ordering::Acquire);
    if orig.is_null() {
        return;
    }

    let orig_fn: PrepareUpdateFn = unsafe { transmute(orig) };

    let base = DISRUPT_BASE.load(Ordering::Acquire);
    if inst.is_null() || base.is_null() {
        unsafe { orig_fn(inst, real_dt, blend_params, collider_comp) };
        return;
    }

    let frame_gen = FRAME_GEN.fetch_add(1, Ordering::Relaxed);
    let key = inst as usize;

    // Paused frame: let vanilla clear sim_dt = 0 and skip simulation
    if real_dt <= 0.0 {
        unsafe { orig_fn(inst, real_dt, blend_params, collider_comp) };

        if let Ok(mut map) = inst_states().lock()
            && let Some(st) = map.get_mut(&key)
        {
            st.should_step = true;
            st.alpha = 1.0;
            st.last_gen = frame_gen;
        }
        return;
    }

    let time_scale = unsafe { read_clock_time_scale(base) };
    let step_dt = time_scale * DT_30HZ;
    let force_reset = unsafe { ptr::read(inst.add(OFFSET_INST_RESET_FLAG)) } != 0;

    let prev_state = inst_states().lock().ok().and_then(|m| m.get(&key).copied());

    // At <=30 FPS, on first frame, on spawn/teleport reset, or when time_scale <= 0:
    // run vanilla PrepareUpdate directly
    if prev_state.is_none() || force_reset || step_dt <= 0.0 || real_dt >= step_dt {
        unsafe { orig_fn(inst, real_dt, blend_params, collider_comp) };

        let new_state = InstState {
            accum: 0.0,
            alpha: 1.0,
            should_step: true,
            just_reset: prev_state.is_none() || force_reset,
            last_world_mat: unsafe { read_world_mat(inst) },
            last_local_vel: unsafe { read_local_vel(inst) },
            last_gen: frame_gen,
        };

        if let Ok(mut map) = inst_states().lock() {
            if map.len() > PRUNE_THRESHOLD {
                map.retain(|_, v| frame_gen.saturating_sub(v.last_gen) < PRUNE_MAX_AGE);
            }

            map.insert(key, new_state);
        }
        return;
    }

    let mut st = prev_state.unwrap();
    st.accum += real_dt;
    st.last_gen = frame_gen;

    if st.accum >= step_dt {
        // 30 Hz physics tick frame: restore last-tick transform/velocity so PrepareUpdate computes
        // the exact 1/30s displacement, rotation delta, and velocity
        let tick_dt = st.accum;

        unsafe {
            write_world_mat(inst, st.last_world_mat);
            write_local_vel(inst, st.last_local_vel);
            orig_fn(inst, tick_dt, blend_params, collider_comp);
        }

        st.last_world_mat = unsafe { read_world_mat(inst) };
        st.last_local_vel = unsafe { read_local_vel(inst) };
        st.accum -= step_dt;

        if st.accum >= step_dt {
            st.accum %= step_dt;
        }

        st.alpha = (st.accum / step_dt).clamp(0.0, 1.0);
        st.should_step = true;
        st.just_reset = false;
    } else {
        // Intermediate high-FPS render frame: keep previous tick's simulation state intact and
        // only propagate live animation-blend weights while StepCloth renders the interpolated pose
        if !blend_params.is_null() {
            unsafe {
                let b0 = ptr::read(blend_params.cast::<u32>());
                let b1 = ptr::read(blend_params.cast::<u32>().add(1));
                ptr::write(inst.add(OFFSET_INST_BLEND_ANIM).cast::<u32>(), b0);
                ptr::write(inst.add(OFFSET_INST_BLEND_TELEPORT).cast::<u32>(), b1);
            }
        }

        // Ensure sim_dt stays non-zero so StepCloth is invoked for smooth interpolation
        let cur_sim_dt = unsafe { ptr::read(inst.add(OFFSET_INST_SIM_DT).cast::<f32>()) };
        if cur_sim_dt <= 0.0 {
            unsafe { ptr::write(inst.add(OFFSET_INST_SIM_DT).cast::<f32>(), step_dt) };
        }

        st.alpha = (st.accum / step_dt).clamp(0.0, 1.0);
        st.should_step = false;
        st.just_reset = false;
    }

    if let Ok(mut map) = inst_states().lock() {
        map.insert(key, st);
    }
}

unsafe extern "system" fn hooked_step_cloth(
    cloth_obj: *mut u8,
    sim_ctx: *mut u8,
    bones: *mut c_void,
    colliders: *mut c_void,
    ext_colliders: *mut c_void,
) {
    let orig = ORIG_STEP_CLOTH.load(Ordering::Acquire);
    if orig.is_null() {
        return;
    }
    let orig_fn: StepClothFn = unsafe { transmute(orig) };

    let base = DISRUPT_BASE.load(Ordering::Acquire);
    if cloth_obj.is_null() || sim_ctx.is_null() || base.is_null() {
        unsafe { orig_fn(cloth_obj, sim_ctx, bones, colliders, ext_colliders) };
        return;
    }

    // Paused frame: let original StepCloth handle early exit
    let sim_dt = unsafe { ptr::read(sim_ctx.add(OFFSET_CTX_SIM_DT).cast::<f32>()) };
    if sim_dt == 0.0 {
        unsafe { orig_fn(cloth_obj, sim_ctx, bones, colliders, ext_colliders) };
        return;
    }

    let inst_key = (sim_ctx as usize).saturating_sub(OFFSET_INST_SIM_CTX);
    let Some(inst_state) = inst_states()
        .lock()
        .ok()
        .and_then(|m| m.get(&inst_key).copied())
    else {
        unsafe { orig_fn(cloth_obj, sim_ctx, bones, colliders, ext_colliders) };
        return;
    };

    let particles =
        unsafe { ptr::read(cloth_obj.add(OFFSET_CLOTH_PARTICLES_PTR).cast::<*mut u8>()) };
    let count =
        unsafe { ptr::read(cloth_obj.add(OFFSET_CLOTH_PARTICLES_COUNT).cast::<u32>()) } as usize;
    if particles.is_null() || count == 0 || count > MAX_PARTICLES {
        unsafe { orig_fn(cloth_obj, sim_ctx, bones, colliders, ext_colliders) };
        return;
    }

    let pose_key = particles as usize;
    let frame_gen = FRAME_GEN.load(Ordering::Relaxed);

    if inst_state.should_step {
        // Snapshot the previous 30 Hz local-space pose BEFORE stepping (avoids 30 Hz saw-tooth
        // from local-frame translation shift)
        let mut prev_pos = Vec::new();
        if !inst_state.just_reset
            && let Ok(map) = pose_caches().lock()
            && let Some(cache) = map.get(&pose_key)
            && cache.curr_pos.len() == count
        {
            prev_pos.extend_from_slice(&cache.curr_pos);
        }

        // Run the 100% unmodified vanilla 30 Hz physics step
        unsafe { orig_fn(cloth_obj, sim_ctx, bones, colliders, ext_colliders) };

        let mut curr_pos = Vec::new();
        unsafe { read_particle_positions(particles, count, &mut curr_pos) };

        let anim_poses = unsafe {
            ptr::read(
                cloth_obj
                    .add(OFFSET_CLOTH_ANIM_POSES_PTR)
                    .cast::<*const u8>(),
            )
        };
        let mut tick_anim_pos = Vec::new();
        unsafe { read_anim_positions(anim_poses, count, &mut tick_anim_pos) };

        let has_prev = prev_pos.len() == count;
        if !has_prev {
            prev_pos.clone_from(&curr_pos);
        }

        // Store (prev_pos, curr_pos) for subsequent interpolation frames
        if let Ok(mut map) = pose_caches().lock() {
            if map.len() > PRUNE_THRESHOLD {
                map.retain(|_, v| frame_gen.saturating_sub(v.last_gen) < PRUNE_MAX_AGE);
            }

            let entry = map.entry(pose_key).or_default();
            entry.prev_pos.clone_from(&prev_pos);
            entry.curr_pos.clone_from(&curr_pos);
            entry.tick_anim_pos.clone_from(&tick_anim_pos);
            entry.last_gen = frame_gen;
        }

        // When running >30 FPS, render at the continuous interpolated `alpha` on the tick frame
        // as well, then restore `curr_pos` so the next tick starts from exact 30 Hz state
        if has_prev && inst_state.alpha < 0.999 {
            unsafe {
                write_interpolated_positions(
                    particles,
                    anim_poses,
                    &prev_pos,
                    &curr_pos,
                    None,
                    inst_state.alpha,
                );

                solve_all_collisions(base, cloth_obj, sim_ctx, colliders, particles, count);

                run_bone_writeback(base, cloth_obj, sim_ctx, bones);
                restore_particle_positions(particles, &curr_pos);
            }
        }
    } else {
        // Intermediate high-FPS render frame: interpolate free particles between the last two
        // 30 Hz poses, move attached particles with the live skeleton (keeping their 30 Hz
        // offset), push out of live body and external (e.g. hand) colliders, re-apply animation
        // bone overrides, write bones, and restore exact 30 Hz particle positions
        let cached = pose_caches().lock().ok().and_then(|mut map| {
            let cache = map.get_mut(&pose_key)?;

            if cache.prev_pos.len() == count && cache.curr_pos.len() == count {
                cache.last_gen = frame_gen;
                Some((
                    cache.prev_pos.clone(),
                    cache.curr_pos.clone(),
                    cache.tick_anim_pos.clone(),
                ))
            } else {
                None
            }
        });

        let Some((prev_pos, curr_pos, tick_anim_pos)) = cached else {
            unsafe { orig_fn(cloth_obj, sim_ctx, bones, colliders, ext_colliders) };
            return;
        };

        unsafe {
            update_frame_colliders_and_anim(base, cloth_obj, sim_ctx, bones, ext_colliders);

            let anim_poses = ptr::read(
                cloth_obj
                    .add(OFFSET_CLOTH_ANIM_POSES_PTR)
                    .cast::<*const u8>(),
            );

            write_interpolated_positions(
                particles,
                anim_poses,
                &prev_pos,
                &curr_pos,
                Some(&tick_anim_pos),
                inst_state.alpha,
            );

            solve_all_collisions(base, cloth_obj, sim_ctx, colliders, particles, count);

            let apply_overrides: ApplyBoneOverridesFn =
                transmute(base.add(RVA_APPLY_BONE_OVERRIDES_FN));
            apply_overrides(cloth_obj, sim_ctx, bones);

            run_bone_writeback(base, cloth_obj, sim_ctx, bones);
            restore_particle_positions(particles, &curr_pos);
        }
    }
}

/// Installs the near-trampoline and hooks `PrepareUpdate` and `StepCloth`.
/// Returns `(applied, total)`
///
/// # Safety
/// `base` must be the base address of the unpacked `Disrupt_b64.dll` module
pub unsafe fn apply(base: *mut u8) -> (usize, usize) {
    DISRUPT_BASE.store(base, Ordering::Release);

    let trampoline =
        unsafe { alloc_near_trampoline(base, &[RVA_CALL_PREPARE_UPDATE, RVA_CALL_STEP_CLOTH], 2) };
    if trampoline.is_null() {
        return (0, TOTAL_PATCHES);
    }

    let stub_prepare = trampoline;
    let stub_step = unsafe { trampoline.add(TRAMPOLINE_STUB_SIZE) };

    unsafe {
        ORIG_PREPARE_UPDATE.store(base.add(RVA_PREPARE_UPDATE_FN).cast(), Ordering::Release);
        ORIG_STEP_CLOTH.store(base.add(RVA_STEP_CLOTH_FN).cast(), Ordering::Release);

        write_abs_jmp_stub(stub_prepare, hooked_prepare_update as *const c_void);
        write_abs_jmp_stub(stub_step, hooked_step_cloth as *const c_void);
        finalize_trampoline(trampoline);
    }

    let mut applied = 0usize;

    //   0x559a6b: call 0x70c9a0 (e8 30 2f 1b 00) -> call stub_prepare -> hooked_prepare_update
    applied += unsafe {
        patch_call_rel32(
            base.add(RVA_CALL_PREPARE_UPDATE),
            &[0xe8, 0x30, 0x2f, 0x1b, 0x00],
            stub_prepare,
        )
    };

    //   0x7ac18f: call 0x7abb90 (e8 fc f9 ff ff) -> call stub_step -> hooked_step_cloth
    applied += unsafe {
        patch_call_rel32(
            base.add(RVA_CALL_STEP_CLOTH),
            &[0xe8, 0xfc, 0xf9, 0xff, 0xff],
            stub_step,
        )
    };

    (applied, TOTAL_PATCHES)
}
