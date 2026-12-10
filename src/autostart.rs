//! "Start with Windows": a value under HKCU's Run key that launches this exe with --hidden,
//! so the app comes up in the tray at logon without a window popping open.

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
    };

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "SublimeNotes";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    pub fn is_enabled() -> bool {
        let (key, name) = (wide(RUN_KEY), wide(VALUE));
        let mut size = 0u32;
        // a size query is enough: the value existing is what "enabled" means
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        r == ERROR_SUCCESS
    }

    pub fn set_enabled(on: bool) -> Result<(), String> {
        let (key, name) = (wide(RUN_KEY), wide(VALUE));
        let r = if on {
            let exe = std::env::current_exe().map_err(|e| format!("can't find this program's path: {e}"))?;
            let cmd = wide(&format!("\"{}\" --hidden", exe.display()));
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    name.as_ptr(),
                    REG_SZ,
                    cmd.as_ptr().cast(),
                    (cmd.len() * 2) as u32,
                )
            }
        } else {
            match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) } {
                ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
                r => r,
            }
        };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("can't change the startup entry: {}", std::io::Error::from_raw_os_error(r as i32)))
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn is_enabled() -> bool {
        false
    }

    pub fn set_enabled(_on: bool) -> Result<(), String> {
        Err("Start with Windows is only available on Windows".into())
    }
}

pub use imp::{is_enabled, set_enabled};
