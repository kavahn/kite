#![recursion_limit = "256"]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod audio;
mod backend;
mod bridges;
mod call;
mod camera;
mod dsp;
mod files;
mod gpu;
mod hotkeys;
mod icons;
mod markdown;
mod media;
mod model3d;
mod screen;
mod rooms;
mod rtc;
mod session;
mod shared;
mod theme;
mod themes;
mod timeline;
mod types;
mod ui;
mod update;
mod video;

use eframe::egui;
use tracing_subscriber::EnvFilter;

/// Only load DLLs from System32 and the app's own folder, never the current directory, so a
/// planted DLL next to a downloaded file can't be picked up.
#[cfg(windows)]
fn harden_dll_search() {
    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories, SetDllDirectoryW,
    };
    unsafe {
        SetDllDirectoryW([0u16].as_ptr());
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_APPLICATION_DIR);
    }
}

fn main() -> eframe::Result<()> {
    #[cfg(windows)]
    harden_dll_search();
    // Before any thread starts: point hardware encoding at the right GPU.
    let prefs = std::fs::read(session::data_dir().join("prefs.json")).unwrap_or_default();
    let encode_gpu = gpu::apply(&gpu::saved_pref(&prefs));
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn,kite=info,livekit=warn"));
    // Windows release builds have no console, so log to a file in the (per-user) data folder.
    #[cfg(all(windows, not(debug_assertions)))]
    {
        let _ = session::private_dir(&session::data_dir());
        match std::fs::File::create(session::data_dir().join("app.log")) {
            Ok(f) => tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(std::sync::Mutex::new(f)).init(),
            Err(_) => tracing_subscriber::fmt().with_env_filter(filter).init(),
        }
    }
    #[cfg(not(all(windows, not(debug_assertions))))]
    tracing_subscriber::fmt().with_env_filter(filter).init();

    // Both aws-lc-rs (matrix-sdk) and ring (livekit's websocket) get compiled in,
    // so rustls can't pick a default and panics on the first TLS connection that
    // doesn't pass one explicitly. Pin aws-lc-rs process-wide.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    if let Some(g) = &encode_gpu {
        tracing::info!("hardware encoding on {} (LIBVA_DRIVER_NAME={:?})", g.label(), std::env::var("LIBVA_DRIVER_NAME").ok());
    }
    session::migrate_old_name();
    files::clean_open_cache();

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = std::sync::mpsc::channel();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(theme::APP_NAME)
            .with_app_id(theme::APP_ID)
            .with_icon(std::sync::Arc::new(theme::window_icon()))
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([600.0, 400.0]),
        ..Default::default()
    };

    // The UI thread runs inside the runtime too, so it can spawn tasks (global shortcuts).
    let _rt_guard = rt.enter();
    let handle = rt.handle().clone();
    let media = media::Media::new();
    let media_ui = media.clone();
    let shared = shared::Shared::new();
    let shared_ui = shared.clone();
    let result = eframe::run_native(
        theme::APP_NAME,
        options,
        Box::new(move |cc| {
            let ev = backend::EvSender::new(ev_tx, cc.egui_ctx.clone());
            let _ = media.ctx.set(cc.egui_ctx.clone());
            let _ = shared.ctx.set(cc.egui_ctx.clone());
            handle.spawn(backend::run(cmd_rx, ev, media, shared));
            Ok(Box::new(ui::App::new(cc, cmd_tx, ev_rx, media_ui, shared_ui)))
        }),
    );
    // Let in-flight leave requests finish.
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
    result
}
