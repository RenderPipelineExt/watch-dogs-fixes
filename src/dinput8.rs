//! `dinput8.dll` proxy exports forwarding to `System32\dinput8.dll`

#![allow(non_snake_case)]

use std::{
    ffi::c_void,
    fmt,
    mem::transmute,
    ptr::null_mut,
    sync::atomic::{AtomicPtr, Ordering},
};

use windows::{
    Win32::{
        Foundation::{E_FAIL, HINSTANCE, S_FALSE},
        System::{
            LibraryLoader::{GetProcAddress, LoadLibraryW},
            SystemInformation::GetSystemDirectoryW,
        },
    },
    core::{GUID, HRESULT, PCSTR, PCWSTR, s},
};

type DirectInput8CreateFn = unsafe extern "system" fn(
    HINSTANCE,
    u32,
    *const GUID,
    *mut *mut c_void,
    *mut c_void,
) -> HRESULT;
type DllCanUnloadNowFn = unsafe extern "system" fn() -> HRESULT;
type DllGetClassObjectFn =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
type DllRegisterServerFn = unsafe extern "system" fn() -> HRESULT;
type DllUnregisterServerFn = unsafe extern "system" fn() -> HRESULT;

static REAL_DIRECT_INPUT8_CREATE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static REAL_DLL_CAN_UNLOAD_NOW: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static REAL_DLL_GET_CLASS_OBJECT: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static REAL_DLL_REGISTER_SERVER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static REAL_DLL_UNREGISTER_SERVER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

#[derive(Debug)]
pub enum LoadRealError {
    NoSystemDirectory,
    LoadFailed(windows::core::Error),
    MissingDirectInput8Create,
}

impl fmt::Display for LoadRealError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSystemDirectory => f.write_str("could not resolve the system directory"),
            Self::LoadFailed(err) => write!(f, "could not load the system dinput8.dll ({err})"),
            Self::MissingDirectInput8Create => {
                f.write_str("the system dinput8.dll has no DirectInput8Create export")
            }
        }
    }
}

/// Loads `System32\dinput8.dll` and caches its exported function pointers
///
/// # Safety
/// Must be called during DLL initialization before forwarded exports are invoked
pub unsafe fn load_real() -> Result<(), LoadRealError> {
    let mut path = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut path[..244])) } as usize;
    if len == 0 {
        return Err(LoadRealError::NoSystemDirectory);
    }

    for (i, &b) in b"\\dinput8.dll\0".iter().enumerate() {
        path[len + i] = u16::from(b);
    }

    let real = unsafe { LoadLibraryW(PCWSTR(path.as_ptr())) }.map_err(LoadRealError::LoadFailed)?;

    let resolve = |name: PCSTR| -> *mut c_void {
        unsafe { GetProcAddress(real, name) }.map_or(null_mut(), |f| f as *const () as *mut c_void)
    };

    REAL_DIRECT_INPUT8_CREATE.store(resolve(s!("DirectInput8Create")), Ordering::Release);
    REAL_DLL_CAN_UNLOAD_NOW.store(resolve(s!("DllCanUnloadNow")), Ordering::Release);
    REAL_DLL_GET_CLASS_OBJECT.store(resolve(s!("DllGetClassObject")), Ordering::Release);
    REAL_DLL_REGISTER_SERVER.store(resolve(s!("DllRegisterServer")), Ordering::Release);
    REAL_DLL_UNREGISTER_SERVER.store(resolve(s!("DllUnregisterServer")), Ordering::Release);

    if REAL_DIRECT_INPUT8_CREATE.load(Ordering::Acquire).is_null() {
        return Err(LoadRealError::MissingDirectInput8Create);
    }
    Ok(())
}

/// # Safety
/// Must be called according to the Win32 `DirectInput8Create` ABI contract
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DirectInput8Create(
    instance: HINSTANCE,
    version: u32,
    riid: *const GUID,
    out_interface: *mut *mut c_void,
    outer: *mut c_void,
) -> HRESULT {
    let func = REAL_DIRECT_INPUT8_CREATE.load(Ordering::Acquire);
    if func.is_null() {
        return E_FAIL;
    }

    let func: DirectInput8CreateFn = unsafe { transmute(func) };
    unsafe { func(instance, version, riid, out_interface, outer) }
}

/// # Safety
/// Must be called according to the COM `DllCanUnloadNow` ABI contract
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    let func = REAL_DLL_CAN_UNLOAD_NOW.load(Ordering::Acquire);
    if func.is_null() {
        return S_FALSE;
    }

    let func: DllCanUnloadNowFn = unsafe { transmute(func) };
    unsafe { func() }
}

/// # Safety
/// Must be called according to the COM `DllGetClassObject` ABI contract
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    riid: *const GUID,
    out_interface: *mut *mut c_void,
) -> HRESULT {
    let func = REAL_DLL_GET_CLASS_OBJECT.load(Ordering::Acquire);
    if func.is_null() {
        return E_FAIL;
    }

    let func: DllGetClassObjectFn = unsafe { transmute(func) };
    unsafe { func(clsid, riid, out_interface) }
}

/// # Safety
/// Must be called according to the COM `DllRegisterServer` ABI contract
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllRegisterServer() -> HRESULT {
    let func = REAL_DLL_REGISTER_SERVER.load(Ordering::Acquire);
    if func.is_null() {
        return E_FAIL;
    }

    let func: DllRegisterServerFn = unsafe { transmute(func) };
    unsafe { func() }
}

/// # Safety
/// Must be called according to the COM `DllUnregisterServer` ABI contract
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllUnregisterServer() -> HRESULT {
    let func = REAL_DLL_UNREGISTER_SERVER.load(Ordering::Acquire);
    if func.is_null() {
        return E_FAIL;
    }

    let func: DllUnregisterServerFn = unsafe { transmute(func) };
    unsafe { func() }
}
