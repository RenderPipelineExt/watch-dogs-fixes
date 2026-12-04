//! INI configuration loader for toggling individual patches
//!
//! Reads `watch-dogs-fixes.ini` next to `dinput8.dll` and creates a commented default file
//! if it does not already exist

use std::{ffi::OsString, fs, os::windows::ffi::OsStringExt, path::PathBuf};

use windows::Win32::{Foundation::HMODULE, System::LibraryLoader::GetModuleFileNameW};

use crate::mem::debug_log;

const CONFIG_FILENAME: &str = "watch-dogs-fixes.ini";

const DEFAULT_CONFIG: &str = "\
# Watch Dogs Fixes configuration
# Set any option to true or false, then restart the game.

[patches]
# Skip intro videos, legal screen timer, title logo, and Press Any Key
skip_intro = true

# Fix coat/cloth physics breaking at frame rates above 30 FPS
cloth_physics_fix = true

# Remove the squared mouse-look response curve (linear mouse look)
mouse_acceleration_fix = true
";

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub skip_intro: bool,
    pub cloth_physics_fix: bool,
    pub mouse_acceleration_fix: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            skip_intro: true,
            cloth_physics_fix: true,
            mouse_acceleration_fix: true,
        }
    }
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_ini(contents: &str) -> Config {
    let mut cfg = Config::default();

    for raw_line in contents.lines() {
        // Strip comments
        let line = raw_line.split(['#', ';']).next().unwrap_or("").trim();
        if line.is_empty() || line.starts_with('[') {
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };

        let Some(flag) = parse_bool(value) else {
            continue;
        };

        match key.trim().to_ascii_lowercase().as_str() {
            "skip_intro" => cfg.skip_intro = flag,
            "cloth_physics_fix" => cfg.cloth_physics_fix = flag,
            "mouse_acceleration_fix" => cfg.mouse_acceleration_fix = flag,
            _ => {}
        }
    }

    cfg
}

/// Returns the full path of `module`, or of the main executable when `module` is `None`
pub fn module_path(module: Option<HMODULE>) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let len = unsafe { GetModuleFileNameW(module, &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(&buf[..len])))
}

/// Returns `file_name` placed in the directory containing `dll_module`
pub fn sibling_path(dll_module: HMODULE, file_name: &str) -> Option<PathBuf> {
    Some(module_path(Some(dll_module))?.with_file_name(file_name))
}

/// Loads `watch-dogs-fixes.ini` from the directory containing `dll_module`, creating it with
/// defaults if missing
pub fn load(dll_module: HMODULE) -> Config {
    let Some(path) = sibling_path(dll_module, CONFIG_FILENAME) else {
        debug_log("Could not resolve DLL path; using default config");
        return Config::default();
    };

    match fs::read_to_string(&path) {
        Ok(contents) => {
            let cfg = parse_ini(&contents);
            debug_log(&format!(
                "Loaded {CONFIG_FILENAME} (skip_intro={}, cloth_physics_fix={}, mouse_acceleration_fix={})",
                cfg.skip_intro, cfg.cloth_physics_fix, cfg.mouse_acceleration_fix
            ));
            cfg
        }
        Err(_) => {
            let _ = fs::write(&path, DEFAULT_CONFIG);
            let cfg = Config::default();
            debug_log(&format!(
                "Created default {CONFIG_FILENAME} (skip_intro={}, cloth_physics_fix={}, mouse_acceleration_fix={})",
                cfg.skip_intro, cfg.cloth_physics_fix, cfg.mouse_acceleration_fix
            ));
            cfg
        }
    }
}
