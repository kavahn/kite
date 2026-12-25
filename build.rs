fn main() {
    let target = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    // libwebrtc's PipeWire/xdg-desktop-portal screen capturer talks D-Bus through GIO, but
    // webrtc-sys doesn't link it for us.
    if target == "linux" {
        for lib in ["gio-2.0", "gobject-2.0", "glib-2.0"] {
            println!("cargo:rustc-link-lib=dylib={lib}");
        }
    }

    // Icon, version and description in the .exe's properties.
    #[cfg(windows)]
    if target == "windows" {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icons/app.ico")
            .set("ProductName", "Kite")
            .set("FileDescription", "Kite")
            .set("CompanyName", "kavahn")
            .set("LegalCopyright", "MIT License");
        if let Err(e) = res.compile() {
            println!("cargo:warning=couldn't embed Windows resources: {e}");
        }
    }
    println!("cargo:rerun-if-changed=assets/icons/app.ico");
}
