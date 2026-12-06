#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod server;
mod state;
mod theme;
mod tunnel;
mod ui;
mod updater;

use config::AppConfig;
use gpui::{
    App, Application, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, prelude::*,
    px, size,
};
use state::{AppState, UiEvent};
use std::path::PathBuf;
use std::sync::Arc;
use ui::{CloseWindow, ViDropApp};

fn main() {
    let app_config = AppConfig::load();

    // Xác định thư mục lưu file: ưu tiên cấu hình đã lưu, mặc định Downloads/ViDrop
    let default_save_dir = dirs::download_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ViDrop");

    let save_dir = app_config
        .save_dir
        .as_deref()
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(default_save_dir);

    if !save_dir.exists() {
        let _ = std::fs::create_dir_all(&save_dir);
    }

    // Xác định địa chỉ IP mạng LAN
    let local_ip = local_ip_address::local_ip()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|_| "127.0.0.1".to_string());

    // Bind cổng cố định 8787 hoặc tự động chọn cổng trống
    let (std_listener, port) = match std::net::TcpListener::bind("0.0.0.0:8787") {
        Ok(l) => (l, 8787),
        Err(_) => {
            let l = std::net::TcpListener::bind("0.0.0.0:0")
                .expect("Không thể bind cổng mạng nào");
            let p = l.local_addr().unwrap().port();
            (l, p)
        }
    };
    std_listener
        .set_nonblocking(true)
        .expect("set_nonblocking failed");

    let (ui_tx, ui_rx) = async_channel::unbounded::<UiEvent>();
    let app_state = Arc::new(AppState::new(ui_tx, port, local_ip, save_dir));
    let tunnel_manager = Arc::new(tunnel::TunnelManager::new());

    // Khởi chạy Tokio runtime nền cho Axum HTTP Server & kiểm tra cập nhật
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .expect("Không thể khởi tạo Tokio runtime");

    let tokio_handle = rt.handle().clone();

    // Khởi chạy Axum HTTP Server
    let state_for_server = app_state.clone();
    rt.spawn(async move {
        let router = server::build_router(state_for_server);
        let tokio_listener = tokio::net::TcpListener::from_std(std_listener)
            .expect("Failed to convert TcpListener to tokio");

        if let Err(e) = axum::serve(tokio_listener, router).await {
            eprintln!("Axum server error: {}", e);
        }
    });

    // Tự động theo dõi thay đổi địa chỉ IP Wi-Fi LAN mỗi 5 giây
    let state_for_ip = app_state.clone();
    rt.spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
        interval.tick().await; // bỏ qua tick đầu tiên ngay lúc khởi động
        loop {
            interval.tick().await;
            let _ = state_for_ip.check_and_update_local_ip();
        }
    });

    // Tự động kiểm tra bản cập nhật mới từ GitHub sau 3 giây khi khởi động
    let state_for_updater = app_state.clone();
    rt.spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        if let Ok(check) = updater::check_github_release().await {
            if let Some(info) = check.update {
                state_for_updater.emit(UiEvent::UpdateAvailable(info));
            }
        }
    });

    // Chạy ứng dụng giao diện native GPUI
    let state_for_app = app_state.clone();
    let tunnel_for_app = tunnel_manager.clone();
    Application::new().run(move |cx: &mut App| {
        cx.bind_keys([KeyBinding::new("cmd-w", CloseWindow, None)]);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(1060.0), px(740.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(880.0), px(620.0))),
            titlebar: Some(TitlebarOptions {
                title: Some(format!("Vi Drop - {}", env!("CARGO_PKG_VERSION")).into()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let state_for_ui = state_for_app.clone();
        let rx_for_ui = ui_rx.clone();
        let handle_for_ui = tokio_handle.clone();
        let config_for_ui = app_config.clone();
        let tunnel_for_ui = tunnel_for_app.clone();

        cx.open_window(options, move |window, cx| {
            cx.new(|cx| {
                ViDropApp::new(
                    state_for_ui,
                    rx_for_ui,
                    handle_for_ui,
                    config_for_ui,
                    tunnel_for_ui,
                    window,
                    cx,
                )
            })
        })
        .expect("Không thể mở cửa sổ ứng dụng Vi Drop");

        cx.activate(true);
    });

    // Dừng Cloudflare Tunnel (nếu đang bật) trước khi thoát
    tunnel_manager.stop(&app_state);
    drop(rt);
}
