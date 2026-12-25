fn main() {
    // libwebrtc's PipeWire/xdg-desktop-portal screen capturer talks D-Bus through GIO, but
    // webrtc-sys doesn't link it for us.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        for lib in ["gio-2.0", "gobject-2.0", "glib-2.0"] {
            println!("cargo:rustc-link-lib=dylib={lib}");
        }
    }
}
