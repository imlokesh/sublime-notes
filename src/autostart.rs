//! "Start with Windows" / "Open at login": launches this program with --hidden at logon, so
//! it comes up in the tray (menu bar) without a window popping open. On Windows a value under
//! HKCU's Run key; on macOS a LaunchAgent in ~/Library/LaunchAgents.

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

#[cfg(target_os = "macos")]
mod imp {
    use std::path::PathBuf;

    const LABEL: &str = "com.imlokesh.sublime-notes";

    fn plist() -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join("Library/LaunchAgents").join(format!("{LABEL}.plist")))
    }

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    }

    /// The login item exists and starts this copy: one left behind by a copy that was moved
    /// or deleted counts as off, and turning it on again rewrites it.
    pub fn is_enabled() -> bool {
        let (Some(p), Ok(exe)) = (plist(), std::env::current_exe()) else { return false };
        let want = format!("<string>{}</string>", xml_escape(&exe.to_string_lossy()));
        std::fs::read_to_string(p).is_ok_and(|xml| xml.contains(&want))
    }

    pub fn set_enabled(on: bool) -> Result<(), String> {
        let path = plist().ok_or("can't find your home folder")?;
        if !on {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("can't remove the login item: {e}")),
                _ => Ok(()),
            };
        }
        // the binary inside the .app: launchd starts it directly, and it finds its bundle
        let exe = std::env::current_exe().map_err(|e| format!("can't find this program's path: {e}"))?;
        let exe = exe.to_string_lossy();
        // running from the dmg, or from where it was downloaded (Gatekeeper's App Translocation
        // runs it from a random read-only path): both paths are gone after a restart
        if exe.starts_with("/Volumes/") || exe.contains("/AppTranslocation/") {
            return Err("move Sublime Notes to Applications and open it from there first".into());
        }
        let exe = xml_escape(&exe);
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
        <string>--hidden</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#
        );
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
        }
        std::fs::write(&path, xml).map_err(|e| format!("can't write the login item: {e}"))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    pub fn is_enabled() -> bool {
        false
    }

    pub fn set_enabled(_on: bool) -> Result<(), String> {
        Err("Starting at login isn't available on this system".into())
    }
}

pub use imp::{is_enabled, set_enabled};
