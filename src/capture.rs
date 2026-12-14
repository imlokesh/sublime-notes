//! Grabs the text selected in whatever app has the focus, by pressing Ctrl+C (Cmd+C on macOS)
//! for it and reading the clipboard. There is no general Windows API for "the selection", and this is
//! what every clipper does. Runs on a worker thread: it sleeps in short polls for up to ~2.5 s.
//!
//! Limits: apps running elevated ignore input sent from a non-elevated process (UIPI), so
//! nothing is captured from them. Only the previous clipboard's text (and HTML, if it had
//! some) is put back afterwards: other formats such as RTF are lost, and a clipboard that held
//! no text at all (an image, files) keeps the copied text instead.

#[cfg(windows)]
mod imp {
    use std::thread::sleep;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
        VIRTUAL_KEY, VK_CONTROL, VK_INSERT, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow};

    const MODIFIERS: [VIRTUAL_KEY; 5] = [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN];
    const VK_C: VIRTUAL_KEY = b'C' as VIRTUAL_KEY;
    const POLL: Duration = Duration::from_millis(10);
    /// Window classes of consoles, where Ctrl+C with nothing selected interrupts the program.
    const CONSOLES: [&str; 4] = ["ConsoleWindowClass", "CASCADIA_HOSTING_WINDOW_CLASS", "mintty", "VirtualConsoleClass"];

    fn held() -> Vec<VIRTUAL_KEY> {
        MODIFIERS.into_iter().filter(|&vk| unsafe { GetAsyncKeyState(vk as i32) } < 0).collect()
    }

    fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
        // Insert is on the navigation block: without the flag it reads as numpad 0
        let ext = if vk == VK_INSERT { KEYEVENTF_EXTENDEDKEY } else { 0 };
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: ext | if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn send(inputs: &[INPUT]) {
        unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
    }

    /// The hotkey's own modifiers are usually still down when it fires: a Ctrl+C sent now
    /// would arrive as Ctrl+Alt+C. Wait for the user to let go; if they don't within a
    /// second, release the keys for them.
    fn wait_for_modifiers() {
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until {
            if held().is_empty() {
                return;
            }
            sleep(POLL);
        }
        let ups: Vec<INPUT> = held().into_iter().map(|vk| key(vk, true)).collect();
        send(&ups);
        sleep(Duration::from_millis(30));
    }

    /// In a console Ctrl+C with no selection is an interrupt that kills the running program;
    /// Ctrl+Insert is only ever copy there (conhost and Windows Terminal both bind it).
    fn copy_key() -> VIRTUAL_KEY {
        let mut buf = [0u16; 64];
        let n = unsafe { GetClassNameW(GetForegroundWindow(), buf.as_mut_ptr(), buf.len() as i32) };
        let class = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        if CONSOLES.contains(&class.as_str()) {
            VK_INSERT
        } else {
            VK_C
        }
    }

    fn clipboard() -> Option<arboard::Clipboard> {
        (0..5).find_map(|_| arboard::Clipboard::new().map_err(|_| sleep(Duration::from_millis(20))).ok())
    }

    /// The user's clipboard from before the capture, as far as we can put it back.
    struct Saved {
        text: Option<String>,
        html: Option<String>,
    }

    impl Saved {
        fn read() -> Saved {
            match clipboard() {
                Some(mut c) => Saved { text: c.get_text().ok(), html: c.get().html().ok() },
                None => Saved { text: None, html: None },
            }
        }

        fn restore(self) {
            let Some(text) = self.text else { return };
            if let Some(mut c) = clipboard() {
                let _ = match self.html {
                    Some(html) => c.set_html(html, Some(text)),
                    None => c.set_text(text),
                };
            }
        }
    }

    pub fn grab_selection() -> Option<String> {
        wait_for_modifiers();
        let before = Saved::read();
        let seq = unsafe { GetClipboardSequenceNumber() };

        let k = copy_key();
        send(&[key(VK_CONTROL, false), key(k, false), key(k, true), key(VK_CONTROL, true)]);

        // the app copies asynchronously; no change in half a second means nothing was selected
        let until = Instant::now() + Duration::from_millis(500);
        while unsafe { GetClipboardSequenceNumber() } == seq {
            if Instant::now() >= until {
                // a slow app (a big Excel range, a remote desktop) may still copy: if it does
                // within another second, put the user's clipboard back over it
                let late = Instant::now() + Duration::from_secs(1);
                while Instant::now() < late {
                    if unsafe { GetClipboardSequenceNumber() } != seq {
                        sleep(Duration::from_millis(50));
                        before.restore();
                        break;
                    }
                    sleep(POLL);
                }
                return None;
            }
            sleep(POLL);
        }
        // the copying app may still hold the clipboard open for a moment
        let mut text = None;
        for _ in 0..10 {
            if let Some(t) = clipboard().and_then(|mut c| c.get_text().ok()) {
                text = Some(t);
                break;
            }
            sleep(Duration::from_millis(20));
        }
        before.restore();
        text.map(|t| t.replace("\r\n", "\n")).filter(|t| !t.trim().is_empty())
    }
}

/// macOS: the same idea with Cmd+C, posted as a CGEvent. macOS only delivers synthetic input
/// from apps the user has allowed under Privacy & Security → Accessibility: `permission`
/// asks for that (macOS shows its own prompt the first time) before a capture starts.
/// The whole previous clipboard is put back, every item in every format.
///
/// Known gap: Cmd+C is sent as the key in the QWERTY C position. On a layout that moves C
/// (Dvorak, Colemak) apps see Cmd+<another letter>, unless the layout is a "– QWERTY ⌘" one.
#[cfg(target_os = "macos")]
mod imp {
    use core_foundation::base::TCFType;
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::string::{CFString, CFStringRef};
    use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardType};
    use objc2_foundation::{NSArray, NSData};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    const POLL: Duration = Duration::from_millis(10);
    /// kVK_ANSI_C: a virtual key code, the same on every keyboard layout's C position
    const KEY_C: u16 = 8;
    const MODIFIERS: u64 = 0x0002_0000 | 0x0004_0000 | 0x0008_0000 | 0x0010_0000; // shift ctrl alt cmd

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        static kAXTrustedCheckOptionPrompt: CFStringRef;
        fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceFlagsState(state: i32) -> u64;
    }

    /// None if captures can work; otherwise what to tell the user. The first call with no
    /// permission makes macOS show its "allow in Accessibility" prompt.
    pub fn permission() -> Option<&'static str> {
        let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
        let opts = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::true_value())]);
        if unsafe { AXIsProcessTrustedWithOptions(opts.as_concrete_TypeRef()) } {
            None
        } else {
            Some("Capturing needs Sublime Notes allowed in System Settings → Privacy & Security → Accessibility")
        }
    }

    fn change_count() -> isize {
        NSPasteboard::generalPasteboard().changeCount()
    }

    /// Everything on the pasteboard: each item with the data of each of its types, so text,
    /// rich text, images and files all come back.
    struct Saved(Vec<Vec<(Retained<NSPasteboardType>, Retained<NSData>)>>);

    impl Saved {
        fn read() -> Saved {
            let pb = NSPasteboard::generalPasteboard();
            let items = pb.pasteboardItems().map(|a| a.to_vec()).unwrap_or_default();
            Saved(
                items
                    .iter()
                    .map(|item| item.types().iter().filter_map(|t| item.dataForType(&t).map(|d| (t, d))).collect())
                    .collect(),
            )
        }

        fn restore(self) {
            let pb = NSPasteboard::generalPasteboard();
            pb.clearContents();
            if self.0.is_empty() {
                return;
            }
            let items: Vec<Retained<ProtocolObject<dyn objc2_app_kit::NSPasteboardWriting>>> = self
                .0
                .into_iter()
                .map(|types| {
                    let item = NSPasteboardItem::new();
                    for (t, d) in types {
                        item.setData_forType(&d, &t);
                    }
                    ProtocolObject::from_retained(item)
                })
                .collect();
            pb.writeObjects(&NSArray::from_retained_slice(&items));
        }
    }

    fn clipboard() -> Option<arboard::Clipboard> {
        (0..5).find_map(|_| arboard::Clipboard::new().map_err(|_| sleep(Duration::from_millis(20))).ok())
    }

    /// The hotkey's Ctrl/Alt are usually still down: give the user a second to let go, so the
    /// app in front doesn't see them alongside the Cmd+C.
    fn wait_for_modifiers() {
        let until = Instant::now() + Duration::from_secs(1);
        // 0 = kCGEventSourceStateCombinedSessionState: what the keyboard is doing right now
        while Instant::now() < until && unsafe { CGEventSourceFlagsState(0) } & MODIFIERS != 0 {
            sleep(POLL);
        }
    }

    fn send_copy() -> bool {
        // a private source: its events don't pick up the modifiers held on the real keyboard
        let Ok(src) = CGEventSource::new(CGEventSourceStateID::Private) else { return false };
        for down in [true, false] {
            let Ok(e) = CGEvent::new_keyboard_event(src.clone(), KEY_C, down) else { return false };
            e.set_flags(CGEventFlags::CGEventFlagCommand);
            e.post(CGEventTapLocation::HID);
        }
        true
    }

    pub fn grab_selection() -> Option<String> {
        wait_for_modifiers();
        let before = Saved::read();
        let seq = change_count();
        if !send_copy() {
            return None;
        }
        let until = Instant::now() + Duration::from_millis(500);
        while change_count() == seq {
            if Instant::now() >= until {
                // a late copy still lands on the user's clipboard: put theirs back over it
                let late = Instant::now() + Duration::from_secs(1);
                while Instant::now() < late {
                    if change_count() != seq {
                        sleep(Duration::from_millis(50));
                        before.restore();
                        break;
                    }
                    sleep(POLL);
                }
                return None;
            }
            sleep(POLL);
        }
        // the count goes up when the app clears the pasteboard, a moment before it writes
        let text = (0..10).find_map(|i| {
            if i > 0 {
                sleep(Duration::from_millis(20));
            }
            clipboard().and_then(|mut c| c.get_text().ok())
        });
        before.restore();
        text.map(|t| t.replace("\r\n", "\n")).filter(|t| !t.trim().is_empty())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    pub fn grab_selection() -> Option<String> {
        None
    }
}

/// None if a capture can run; otherwise why it can't (macOS: no Accessibility permission).
#[cfg(target_os = "macos")]
pub use imp::permission;
#[cfg(not(target_os = "macos"))]
pub fn permission() -> Option<&'static str> {
    None
}

pub use imp::grab_selection;
