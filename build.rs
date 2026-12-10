// Embeds assets/icon.ico in the Windows exe as icon resource 1: Explorer, the Start menu
// shortcut and the taskbar show it, and main.rs loads it for the window and the tray.
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("assets/icon.ico", "1");
        res.compile().expect("can't embed the icon");
    }
}
