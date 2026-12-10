//! Grabs the text selected in whatever app has the focus, by pressing Ctrl+C for it and
//! reading the clipboard. There is no general Windows API for "the selection", and this is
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

#[cfg(not(windows))]
mod imp {
    pub fn grab_selection() -> Option<String> {
        None
    }
}

pub use imp::grab_selection;
