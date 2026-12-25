#![recursion_limit = "256"]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod audio;
mod backend;
mod bridges;
mod call;
mod camera;
mod dsp;
mod files;
mod hotkeys;
mod icons;
mod markdown;
mod media;
mod screen;
mod rtc;
mod session;
mod shared;
mod theme;
mod themes;
mod timeline;
mod types;
mod ui;

use eframe::egui;
use tracing_subscriber::EnvFilter;

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("warn,matrix_client=info,livekit=warn")),
        )
        .init();

    // Both aws-lc-rs (matrix-sdk) and ring (livekit's websocket) get compiled in,
    // so rustls can't pick a default and panics on the first TLS connection that
    // doesn't pass one explicitly. Pin aws-lc-rs process-wide.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = std::sync::mpsc::channel();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(theme::APP_NAME)
            .with_app_id(theme::APP_NAME)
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
        "matrix-client",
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
