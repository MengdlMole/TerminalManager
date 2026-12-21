#![cfg(windows)]

use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::{
    Foundation::FreeLibrary,
    System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_AS_DATAFILE},
    UI::WindowsAndMessaging::{DestroyIcon, LoadImageW, IMAGE_ICON},
};

#[test]
fn desktop_exe_contains_loadable_taskbar_and_caption_icons() {
    let path: Vec<_> = std::ffi::OsStr::new(env!("CARGO_BIN_EXE_terminal-manager-native"))
        .encode_wide()
        .chain([0])
        .collect();
    // SAFETY: load only resources from the executable built by Cargo. The path
    // is NUL-terminated and each non-shared icon is destroyed before unloading.
    unsafe {
        let module = LoadLibraryExW(
            path.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_AS_DATAFILE,
        );
        assert!(!module.is_null(), "{}", std::io::Error::last_os_error());
        for size in [16, 32, 48, 64] {
            let icon = LoadImageW(
                module,
                std::ptr::without_provenance(101),
                IMAGE_ICON,
                size,
                size,
                0,
            );
            assert!(
                !icon.is_null(),
                "{size}px: {}",
                std::io::Error::last_os_error()
            );
            DestroyIcon(icon);
        }
        FreeLibrary(module);
    }
}
