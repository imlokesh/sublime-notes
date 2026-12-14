//! Themes as far as the native side cares: the window's own colour (shown before the page
//! paints and while it resizes) and whether its title bar is light or dark. The page's CSS has
//! the real colours; the backgrounds here are copies of each theme's `--bg`.

/// What settings.json "theme" may be. "system" is Paper or Graphite, following the OS.
pub const THEMES: [&str; 7] = ["system", "paper", "graphite", "midnight", "fluent", "ember", "sublime"];
/// What settings.json "editor_font" may be.
pub const EDITOR_FONTS: [&str; 3] = ["mono", "sans", "serif"];
pub const DEFAULT_THEME: &str = "paper";

/// A concrete theme: "system" becomes Paper or Graphite, anything unknown becomes the default.
pub fn resolve(name: &str, os_light: bool) -> &'static str {
    match name {
        "system" if os_light => "paper",
        "system" => "graphite",
        _ => THEMES.iter().copied().find(|&t| t == name && t != "system").unwrap_or(DEFAULT_THEME),
    }
}

pub fn is_dark(resolved: &str) -> bool {
    resolved != "paper"
}

/// The theme's page background, for the window and webview behind the page.
pub fn background(resolved: &str) -> (u8, u8, u8, u8) {
    match resolved {
        "graphite" => (0x16, 0x16, 0x1a, 255),
        "midnight" => (0x0f, 0x17, 0x2a, 255),
        "fluent" => (0x20, 0x20, 0x20, 255),
        "ember" => (0x1a, 0x17, 0x16, 255),
        "sublime" => (0x23, 0x24, 0x1f, 255),
        _ => (0xfb, 0xfa, 0xf7, 255),
    }
}

/// Whether Windows is set to light mode for apps (Settings → Personalization → Colors).
#[cfg(windows)]
pub fn os_prefers_light() -> bool {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut data = 1u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    // no value at all means Windows never left its light default
    r != ERROR_SUCCESS || data != 0
}

/// Whether macOS is in light mode, as AppKit sees it right now (Auto mode included). Only
/// asked while the theme is "system", when the window passes None to tao and the app's
/// appearance follows the OS's. Main thread only; anywhere else it says light.
#[cfg(target_os = "macos")]
pub fn os_prefers_light() -> bool {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication};
    use objc2_foundation::NSArray;
    let Some(mtm) = MainThreadMarker::new() else { return true };
    let names = unsafe { NSArray::from_slice(&[NSAppearanceNameAqua, NSAppearanceNameDarkAqua]) };
    let best = NSApplication::sharedApplication(mtm).effectiveAppearance().bestMatchFromAppearancesWithNames(&names);
    !best.is_some_and(|n| &*n == unsafe { NSAppearanceNameDarkAqua })
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn os_prefers_light() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_follows_windows_and_unknown_names_fall_back_to_paper() {
        assert_eq!(resolve("system", true), "paper");
        assert_eq!(resolve("system", false), "graphite");
        assert_eq!(resolve("midnight", true), "midnight");
        assert_eq!(resolve("sublime", false), "sublime");
        assert_eq!(resolve("neon", false), "paper");
        assert_eq!(resolve("", false), "paper");
    }

    #[test]
    fn only_paper_is_light() {
        for t in THEMES {
            let r = resolve(t, true);
            assert_eq!(is_dark(r), r != "paper", "{t}");
        }
        assert_eq!(background("paper"), (0xfb, 0xfa, 0xf7, 255));
        assert_eq!(background("graphite"), (0x16, 0x16, 0x1a, 255));
        assert_eq!(background("sublime"), (0x23, 0x24, 0x1f, 255));
    }
}
