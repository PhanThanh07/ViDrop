use crate::config::AppConfig;
use crate::state::{
    AppState, ConnectedPeer, IncomingTransfer, PairRequestEvent, ReceivedFile, ServerInfo,
    SharedFileForMobile, UiEvent, UpdateInfo, format_size,
};
use crate::theme::ThemePalette;
use crate::tunnel::TunnelManager;
use crate::updater;
use async_channel::Receiver;
use gpui::{
    AnyElement, Bounds, ClipboardItem, Context, ExternalPaths, FocusHandle, FontWeight, Hsla,
    PathPromptOptions, SharedString, Task, Window, actions, canvas, div, fill, point, prelude::*,
    px, relative, rgb, rgba, size,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

actions!(vidrop, [CloseWindow]);

#[derive(Clone, Debug)]
enum ConfirmAction {
    DisconnectPeer { peer_name: String },
    ClearReceivedFiles,
}

#[derive(Clone, Debug)]
struct ConfirmModalState {
    title: String,
    desc: String,
    confirm_text: String,
    action: ConfirmAction,
}

#[derive(Clone, Debug)]
struct UpdateProgressModalState {
    version: String,
    release_url: String,
    downloaded: u64,
    total: Option<u64>,
    stage: String,
    error: Option<String>,
}

pub struct ViDropApp {
    state: Arc<AppState>,
    tunnel_manager: Arc<TunnelManager>,
    tokio_handle: tokio::runtime::Handle,
    focus_handle: FocusHandle,
    server_info: ServerInfo,
    active_peer: Option<ConnectedPeer>,
    shared_files: Vec<SharedFileForMobile>,
    received_files: Vec<ReceivedFile>,
    active_transfers: Vec<IncomingTransfer>,
    dark_mode: bool,
    config: AppConfig,

    // Internet Tunnel (Cloudflare Quick Tunnel)
    tunnel_starting: bool,
    tunnel_status_msg: Option<String>,

    // Modals & notifications
    pair_modal: Option<PairRequestEvent>,
    confirm_modal: Option<ConfirmModalState>,
    update_banner: Option<UpdateInfo>,
    update_progress: Option<UpdateProgressModalState>,
    is_checking_update: bool,
    toast_message: Option<String>,
    toast_seq: u64,
    _toast_task: Option<Task<()>>,
    _event_task: Task<()>,
}

impl ViDropApp {
    pub fn new(
        state: Arc<AppState>,
        ui_rx: Receiver<UiEvent>,
        tokio_handle: tokio::runtime::Handle,
        config: AppConfig,
        tunnel_manager: Arc<TunnelManager>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let server_info = state
            .get_server_info()
            .expect("Không thể khởi tạo thông tin máy chủ");
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);

        let dark_mode = config.dark_mode;

        // Lắng nghe sự kiện realtime từ Axum server và tác vụ nền (zero-polling, 100% reactive)
        let event_task = cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = ui_rx.recv().await {
                let res = this.update_in(cx, |view, window, cx| {
                    view.handle_ui_event(event, window, cx);
                });
                if res.is_err() {
                    break;
                }
            }
        });

        Self {
            state,
            tunnel_manager,
            tokio_handle,
            focus_handle,
            server_info,
            active_peer: None,
            shared_files: Vec::new(),
            received_files: Vec::new(),
            active_transfers: Vec::new(),
            dark_mode,
            config,
            tunnel_starting: false,
            tunnel_status_msg: None,
            pair_modal: None,
            confirm_modal: None,
            update_banner: None,
            update_progress: None,
            is_checking_update: false,
            toast_message: None,
            toast_seq: 0,
            _toast_task: None,
            _event_task: event_task,
        }
    }

    fn handle_ui_event(&mut self, event: UiEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            UiEvent::TokenRefreshed(info) => {
                let ip_changed = self.server_info.local_ip != info.local_ip;
                let new_ip = info.local_ip.clone();
                self.server_info = info;
                if ip_changed && !self.server_info.is_internet_mode {
                    self.show_toast(
                        format!("📡 Đã tự động cập nhật địa chỉ Wi-Fi mới: {}", new_ip),
                        cx,
                    );
                }
            }
            UiEvent::PairRequest(req) => {
                self.pair_modal = Some(req);
                window.activate_window();
                cx.activate(true);
            }
            UiEvent::PairRequestCancelled { request_id } => {
                if let Some(ref active_req) = self.pair_modal {
                    if active_req.request_id == request_id {
                        self.pair_modal = None;
                        self.show_toast("⏳ Yêu cầu kết nối đã hết thời gian chờ.", cx);
                    }
                }
            }
            UiEvent::PeerConnected(peer) => {
                let name = peer.client_name.clone();
                self.active_peer = Some(peer);
                self.show_toast(format!("📱 Thiết bị '{}' đã kết nối!", name), cx);
            }
            UiEvent::PeerDisconnected => {
                self.active_peer = None;
                self.shared_files.clear();
                self.received_files.clear();
                self.active_transfers.clear();
                self.show_toast("🔌 Thiết bị đã ngắt kết nối", cx);
            }
            UiEvent::UploadProgress(transfer) => {
                if let Some(existing) = self
                    .active_transfers
                    .iter_mut()
                    .find(|t| t.transfer_id == transfer.transfer_id)
                {
                    *existing = transfer;
                } else {
                    self.active_transfers.push(transfer);
                }
            }
            UiEvent::UploadFinished { transfer_id } => {
                self.active_transfers
                    .retain(|t| t.transfer_id != transfer_id);
            }
            UiEvent::FileReceived(file) => {
                let display_name = if file.original_name.is_empty() {
                    file.filename.clone()
                } else {
                    file.original_name.clone()
                };
                self.received_files.push(file);
                self.show_toast(format!("📥 Đã nhận: {}", display_name), cx);
            }
            UiEvent::ReceivedFilesReset => {
                self.received_files.clear();
                self.active_transfers.clear();
            }
            UiEvent::SharedFilesUpdated(files) => {
                self.shared_files = files;
            }
            UiEvent::SaveDirectoryChanged(path) => {
                self.server_info.save_dir = path;
            }
            UiEvent::UpdateAvailable(info) => {
                self.update_banner = Some(info);
            }
            UiEvent::UpdateProgress {
                downloaded,
                total,
                stage,
            } => {
                if let Some(ref mut progress) = self.update_progress {
                    progress.downloaded = downloaded;
                    if total.is_some() {
                        progress.total = total;
                    }
                    progress.stage = stage;
                }
            }
            UiEvent::UpdateFailed(err) => {
                if let Some(ref mut progress) = self.update_progress {
                    progress.error = Some(err.clone());
                    progress.stage = "Quá trình cập nhật không thể hoàn tất.".to_string();
                }
                self.show_toast(format!("❌ {}", err), cx);
            }
            UiEvent::TunnelStatus(msg) => {
                self.tunnel_status_msg = Some(msg);
            }
            UiEvent::TunnelReady(info) => {
                self.server_info = info;
                self.tunnel_starting = false;
                self.tunnel_status_msg = None;
                self.show_toast(
                    "🌐 Đã bật chế độ Internet (HTTPS)! Điện thoại 4G/5G có thể quét mã QR ngay.",
                    cx,
                );
            }
            UiEvent::TunnelStopped { info, error } => {
                self.server_info = info;
                self.tunnel_starting = false;
                self.tunnel_status_msg = None;
                if let Some(err) = error {
                    self.show_toast(format!("⚠️ {}", err), cx);
                }
            }
        }
        cx.notify();
    }

    fn show_toast(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let current_seq = self.toast_seq;
        self.toast_message = Some(message.into());
        cx.notify();

        let timer_task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(2800))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.toast_seq == current_seq {
                    view.toast_message = None;
                    cx.notify();
                }
            });
        });
        self._toast_task = Some(timer_task);
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.dark_mode = !self.dark_mode;
        self.config.dark_mode = self.dark_mode;
        self.config.save();
        if self.dark_mode {
            self.show_toast("🌙 Đã bật Giao diện tối", cx);
        } else {
            self.show_toast("☀️ Đã bật Giao diện sáng", cx);
        }
    }

    fn disconnect_and_clear_ui(&mut self) {
        self.state.disconnect_active_peer();
        self.active_peer = None;
        self.pair_modal = None;
        self.shared_files.clear();
        self.received_files.clear();
        self.active_transfers.clear();
    }

    fn toggle_internet_mode(&mut self, cx: &mut Context<Self>) {
        // Luôn ngắt kết nối thiết bị hiện có và dọn trạng thái phiên khi chuyển giữa LAN ↔ Internet
        let had_peer = self.active_peer.is_some();
        self.disconnect_and_clear_ui();

        if self.server_info.is_internet_mode || self.tunnel_starting {
            let was_internet = self.server_info.is_internet_mode;
            self.tunnel_starting = false;
            self.tunnel_status_msg = None;

            if was_internet && had_peer {
                // Đợi ngắn 180ms để sự kiện SSE "disconnected" kịp đẩy qua Cloudflare xuống điện thoại trước khi đóng tunnel
                let tm = self.tunnel_manager.clone();
                let st = self.state.clone();
                self.tokio_handle.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(180)).await;
                    tm.stop(&st);
                });
            } else {
                self.tunnel_manager.stop(&self.state);
            }

            if had_peer {
                self.show_toast(
                    "📡 Đã ngắt kết nối hiện tại và tắt chế độ Internet (quay về LAN)",
                    cx,
                );
            } else {
                self.show_toast("📡 Đã tắt chế độ Internet — chuyển về mạng LAN (Wi-Fi)", cx);
            }
        } else {
            self.tunnel_starting = true;
            self.tunnel_status_msg = Some("🌐 Đang khởi tạo đường hầm Cloudflare...".to_string());
            self.tunnel_manager
                .start(self.state.clone(), &self.tokio_handle);
            if had_peer {
                self.show_toast(
                    "🔌 Đã ngắt kết nối LAN hiện tại để chuyển sang chế độ Internet...",
                    cx,
                );
            } else {
                cx.notify();
            }
        }
    }

    fn refresh_internet_tunnel(&mut self, cx: &mut Context<Self>) {
        if !self.server_info.is_internet_mode {
            return;
        }
        // Ngắt phiên cũ và tạo đường hầm + link rút gọn mới
        self.disconnect_and_clear_ui();
        self.tunnel_starting = true;
        self.tunnel_status_msg = Some("🔄 Đang tạo link Internet mới...".to_string());
        self.tunnel_manager
            .start(self.state.clone(), &self.tokio_handle);
        cx.notify();
    }

    fn copy_link(&mut self, cx: &mut Context<Self>) {
        let url = self.server_info.copy_url().to_string();
        cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
        self.show_toast(format!("📋 Đã sao chép: {}", url), cx);
    }

    fn open_save_directory(&mut self, cx: &mut Context<Self>) {
        let dir = self.state.current_save_dir();
        if !dir.exists() {
            let _ = std::fs::create_dir_all(&dir);
        }
        cx.open_with_system(&dir);
    }

    fn select_save_directory(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Chọn thư mục lưu file nhận từ Vi Drop".into()),
        });

        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(dir_path) = paths.into_iter().next() {
                    let _ = this.update(cx, |view, cx| match view.state.set_save_directory(dir_path) {
                        Ok(saved_str) => {
                            view.server_info.save_dir = saved_str.clone();
                            view.config.save_dir = Some(saved_str);
                            view.config.save();
                            view.show_toast("📁 Đã đổi thư mục lưu thành công!", cx);
                        }
                        Err(err) => {
                            view.show_toast(format!("❌ Không thể đổi thư mục: {}", err), cx);
                        }
                    });
                }
            }
        })
        .detach();
    }

    fn select_and_share_files(&mut self, cx: &mut Context<Self>) {
        if self.active_peer.is_none() {
            self.show_toast("⚠️ Vui lòng kết nối với điện thoại trước khi gửi file", cx);
            return;
        }

        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Chọn file gửi sang điện thoại".into()),
        });

        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if !paths.is_empty() {
                    let _ = this.update(cx, |view, cx| {
                        view.share_paths(paths, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn share_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let Some(peer_name) = self.active_peer.as_ref().map(|p| p.client_name.clone()) else {
            self.show_toast("⚠️ Vui lòng kết nối với điện thoại trước khi gửi file", cx);
            return;
        };

        match self.state.share_file_paths(paths) {
            Ok((updated, added)) => {
                self.shared_files = updated;
                if added > 0 {
                    self.show_toast(
                        format!("📤 Đã thêm {} file vào danh sách gửi sang {}", added, peer_name),
                        cx,
                    );
                } else {
                    self.show_toast("⚠️ Không tìm thấy file hợp lệ để gửi", cx);
                }
            }
            Err(err) => {
                self.show_toast(format!("❌ {}", err), cx);
            }
        }
    }

    fn remove_shared_file(&mut self, id: String, cx: &mut Context<Self>) {
        self.shared_files = self.state.remove_shared_file(&id);
        self.show_toast("🗑️ Đã xóa file khỏi danh sách chia sẻ", cx);
    }

    fn open_received_file(&mut self, id: String, cx: &mut Context<Self>) {
        match self.state.find_received_path(&id) {
            Ok(path) => cx.open_with_system(&path),
            Err(err) => self.show_toast(format!("❌ {}", err), cx),
        }
    }

    fn reveal_received_file(&mut self, id: String, cx: &mut Context<Self>) {
        match self.state.find_received_path(&id) {
            Ok(path) => cx.reveal_path(&path),
            Err(err) => self.show_toast(format!("❌ {}", err), cx),
        }
    }

    fn delete_received_file(&mut self, id: String, cx: &mut Context<Self>) {
        self.received_files = self.state.delete_received_file(&id);
        self.show_toast("🗑️ Đã xóa file khỏi danh sách", cx);
    }

    fn prompt_clear_received(&mut self, cx: &mut Context<Self>) {
        if self.received_files.is_empty() {
            return;
        }
        self.confirm_modal = Some(ConfirmModalState {
            title: "Xóa toàn bộ danh sách?".to_string(),
            desc: "Danh sách các file đã nhận trong phiên sẽ bị xóa khỏi giao diện. Các file đã tải về trong thư mục ViDrop vẫn được giữ nguyên trên đĩa.".to_string(),
            confirm_text: "Xóa tất cả".to_string(),
            action: ConfirmAction::ClearReceivedFiles,
        });
        cx.notify();
    }

    fn prompt_disconnect_peer(&mut self, cx: &mut Context<Self>) {
        let Some(peer) = self.active_peer.as_ref() else {
            return;
        };
        let name = peer.client_name.clone();
        self.confirm_modal = Some(ConfirmModalState {
            title: "Ngắt kết nối thiết bị?".to_string(),
            desc: format!(
                "Bạn có chắc muốn ngắt kết nối với '{}'? Thiết bị sẽ bị ngắt và toàn bộ danh sách chia sẻ / nhận trong phiên này sẽ được làm sạch.",
                name
            ),
            confirm_text: "Ngắt kết nối".to_string(),
            action: ConfirmAction::DisconnectPeer { peer_name: name },
        });
        cx.notify();
    }

    fn execute_confirm_modal(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.confirm_modal.take() else {
            return;
        };
        match modal.action {
            ConfirmAction::DisconnectPeer { peer_name } => {
                self.state.disconnect_active_peer();
                self.active_peer = None;
                self.shared_files.clear();
                self.received_files.clear();
                self.active_transfers.clear();
                self.show_toast(
                    format!(
                        "🔌 Đã ngắt kết nối với '{}' và làm sạch trạng thái",
                        peer_name
                    ),
                    cx,
                );
            }
            ConfirmAction::ClearReceivedFiles => {
                self.received_files = self.state.clear_received_files();
                self.show_toast("🧹 Đã dọn sạch danh sách file", cx);
            }
        }
    }

    fn respond_pair_request(&mut self, accept: bool, cx: &mut Context<Self>) {
        let Some(req) = self.pair_modal.take() else {
            return;
        };
        match self.state.respond_pair_request(&req.request_id, accept) {
            Ok(()) => {
                if accept {
                    self.show_toast("🤝 Đã chấp nhận kết nối với thiết bị!", cx);
                } else {
                    self.show_toast("❌ Đã từ chối yêu cầu kết nối.", cx);
                }
            }
            Err(err) => {
                self.show_toast(format!("⚠️ {}", err), cx);
            }
        }
    }

    fn check_update_manual(&mut self, cx: &mut Context<Self>) {
        if self.is_checking_update {
            return;
        }
        self.is_checking_update = true;
        cx.notify();

        let (tx, rx) = async_channel::bounded(1);
        self.tokio_handle.spawn(async move {
            let res = updater::check_github_release().await;
            let _ = tx.send(res).await;
        });

        cx.spawn(async move |this, cx| {
            let res = rx.recv().await;
            let _ = this.update(cx, |view, cx| {
                view.is_checking_update = false;
                match res {
                    Ok(Ok(check)) => {
                        if let Some(info) = check.update {
                            let ver = info.version.clone();
                            view.update_banner = Some(info);
                            view.show_toast(format!("🚀 Phát hiện phiên bản mới: v{}", ver), cx);
                        } else {
                            view.show_toast(
                                format!(
                                    "✅ Bạn đang dùng phiên bản mới nhất (v{})",
                                    check.current_version
                                ),
                                cx,
                            );
                        }
                    }
                    Ok(Err(err)) => {
                        view.show_toast(format!("❌ {}", err), cx);
                    }
                    Err(_) => {
                        view.show_toast("❌ Không thể kiểm tra cập nhật", cx);
                    }
                }
            });
        })
        .detach();
    }

    fn start_ota_update(&mut self, info: UpdateInfo, cx: &mut Context<Self>) {
        if self.update_progress.is_some() {
            return;
        }

        // Nếu bản phát hành cũ không có asset OTA phù hợp -> mở trang Release trên trình duyệt
        if info.asset_url.is_none() {
            cx.open_url(&info.release_url);
            self.show_toast("🌐 Mở trang GitHub Release để tải bản cập nhật thủ công", cx);
            return;
        }

        self.update_banner = None;
        self.update_progress = Some(UpdateProgressModalState {
            version: info.version.clone(),
            release_url: info.release_url.clone(),
            downloaded: 0,
            total: info.asset_size,
            stage: "Đang kết nối tới GitHub...".to_string(),
            error: None,
        });
        cx.notify();

        let ui_tx = self.state.ui_tx.clone();
        self.tokio_handle.spawn(async move {
            if let Err(err) = updater::download_and_install_update(info, ui_tx.clone()).await {
                let _ = ui_tx.try_send(UiEvent::UpdateFailed(err));
            }
        });
    }

    // ----------------- Render Helpers -----------------

    fn render_header(&self, t: &ThemePalette, cx: &mut Context<Self>) -> impl IntoElement {
        let is_connected = self.active_peer.is_some();
        let peer_label = if let Some(ref peer) = self.active_peer {
            format!(
                "🟢 {} ({})",
                peer.client_name,
                if peer.device_info.is_empty() {
                    "Di động"
                } else {
                    &peer.device_info
                }
            )
        } else {
            "Sẵn sàng (Chưa có thiết bị)".to_string()
        };

        let update_label = if self.is_checking_update {
            "Đang tìm..."
        } else {
            "Cập nhật"
        };

        let (theme_icon, theme_label) = if self.dark_mode {
            ("☀️", "Giao diện sáng")
        } else {
            ("🌙", "Giao diện tối")
        };

        let network_text = if self.server_info.is_internet_mode {
            "Internet (HTTPS)".to_string()
        } else if self.tunnel_starting {
            "Đang mở Internet...".to_string()
        } else {
            format!(
                "Wi-Fi: {}:{}",
                self.server_info.local_ip, self.server_info.port
            )
        };

        div()
            .flex()
            .items_center()
            .justify_between()
            .pb(px(12.0))
            .border_b_1()
            .border_color(t.border)
            .flex_shrink_0()
            .gap_3()
            // Brand left
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .flex_shrink_0()
                    .child(
                        div()
                            .size(px(42.0))
                            .rounded(px(12.0))
                            .bg(rgb(0x0284c7))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(20.0))
                            .text_color(gpui::white())
                            .shadow_md()
                            .child("⚡"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(20.0))
                                    .font_weight(FontWeight::EXTRA_BOLD)
                                    .text_color(t.text_main)
                                    .line_height(px(24.0))
                                    .child("Vi Drop"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(t.text_muted)
                                    .child("Truyền file nội bộ P2P"),
                            ),
                    ),
            )
            // Controls right
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .flex_wrap()
                    .justify_end()
                    // Peer status pill
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded_full()
                            .border_1()
                            .bg(if is_connected {
                                t.badge_live_bg
                            } else {
                                t.bg_card_sub
                            })
                            .border_color(if is_connected {
                                t.badge_live_border
                            } else {
                                t.border
                            })
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if is_connected {
                                t.badge_live_text
                            } else {
                                t.text_muted
                            })
                            .child(
                                div()
                                    .size(px(8.0))
                                    .rounded_full()
                                    .bg(if is_connected { t.success } else { t.text_dim }),
                            )
                            .child(peer_label)
                            .when(is_connected, |el| {
                                let danger = t.danger;
                                let danger_bg = t.danger_soft_bg;
                                let danger_border = t.danger_soft_border;
                                el.child(
                                    div()
                                        .id("btn-disconnect-peer")
                                        .px(px(9.0))
                                        .py(px(2.0))
                                        .rounded_full()
                                        .bg(danger_bg)
                                        .border_1()
                                        .border_color(danger_border)
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(danger)
                                        .cursor_pointer()
                                        .hover(move |s| {
                                            s.bg(rgba(0xef444440)).border_color(danger)
                                        })
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.prompt_disconnect_peer(cx);
                                        }))
                                        .child("Ngắt kết nối"),
                                )
                            }),
                    )
                    // Check Update button
                    .child({
                        let hover_bg = t.btn_outline_hover;
                        let hover_border = t.border_active;
                        div()
                            .id("btn-check-update")
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded_full()
                            .bg(t.bg_card)
                            .border_1()
                            .border_color(t.border)
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_main)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg).border_color(hover_border))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.check_update_manual(cx);
                            }))
                            .child("🔄")
                            .child(update_label)
                    })
                    // Theme toggle button
                    .child({
                        let hover_bg = t.btn_outline_hover;
                        let hover_border = t.border_active;
                        div()
                            .id("btn-toggle-theme")
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded_full()
                            .bg(t.bg_card)
                            .border_1()
                            .border_color(t.border)
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_main)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg).border_color(hover_border))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.toggle_theme(cx);
                            }))
                            .child(theme_icon)
                            .child(theme_label)
                    })
                    // Network pill
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .px(px(13.0))
                            .py(px(6.0))
                            .rounded_full()
                            .bg(t.badge_live_bg)
                            .border_1()
                            .border_color(t.badge_live_border)
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.badge_live_text)
                            .child(div().size(px(8.0)).rounded_full().bg(t.success))
                            .child(network_text),
                    ),
            )
    }

    fn render_update_banner(
        &self,
        info: &UpdateInfo,
        t: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let title = format!("⚡ Đã có Vi Drop v{}!", info.version);
        let changelog = info
            .body
            .as_deref()
            .map(|b| {
                let clean = b.replace('\r', " ").replace('\n', " ");
                let trimmed = clean.trim();
                if trimmed.chars().count() > 75 {
                    let s: String = trimmed.chars().take(75).collect();
                    format!("{}...", s)
                } else {
                    trimmed.to_string()
                }
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Nhấn Cập nhật ngay để tải và cài đặt tự động.".to_string());

        let info_for_click = info.clone();
        let primary_hover = t.primary_hover;
        let ghost_hover = t.ghost_hover;

        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .px(px(16.0))
            .py(px(10.0))
            .rounded(px(12.0))
            .bg(t.banner_bg)
            .border_1()
            .border_color(t.border_active)
            .flex_shrink_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(t.primary)
                            .text_color(gpui::white())
                            .text_size(px(11.0))
                            .font_weight(FontWeight::BOLD)
                            .child("MỚI"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.text_main)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(t.text_muted)
                                    .child(changelog),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .flex_shrink_0()
                    .child(
                        div()
                            .id("btn-apply-ota-update")
                            .px(px(13.0))
                            .py(px(6.0))
                            .rounded(px(10.0))
                            .bg(t.primary)
                            .text_color(gpui::white())
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .hover(move |s| s.bg(primary_hover))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.start_ota_update(info_for_click.clone(), cx);
                            }))
                            .child("Cập nhật ngay"),
                    )
                    .child(
                        div()
                            .id("btn-dismiss-update")
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(8.0))
                            .text_color(t.text_dim)
                            .text_size(px(14.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(ghost_hover))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.update_banner = None;
                                cx.notify();
                            }))
                            .child("✕"),
                    ),
            )
    }

    fn render_qr_canvas(&self) -> impl IntoElement {
        let qr = self.server_info.qr_matrix.clone();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let n = qr.size;
                if n == 0 {
                    return;
                }
                let total_w: f32 = bounds.size.width.into();
                let total_h: f32 = bounds.size.height.into();
                let side = total_w.min(total_h);
                let cell = side / (n as f32);
                let origin_x: f32 = bounds.origin.x.into();
                let origin_y: f32 = bounds.origin.y.into();
                let pad_x = (total_w - side) * 0.5;
                let pad_y = (total_h - side) * 0.5;
                let dark_color: Hsla = rgb(0x0f172a).into();

                for y in 0..n {
                    for x in 0..n {
                        if qr.is_dark(x, y) {
                            let x0 = origin_x + pad_x + (x as f32) * cell;
                            let y0 = origin_y + pad_y + (y as f32) * cell;
                            let x1 = origin_x + pad_x + ((x + 1) as f32) * cell;
                            let y1 = origin_y + pad_y + ((y + 1) as f32) * cell;
                            let w = (x1 - x0).ceil().max(1.0);
                            let h = (y1 - y0).ceil().max(1.0);
                            window.paint_quad(fill(
                                Bounds::new(point(px(x0), px(y0)), size(px(w), px(h))),
                                dark_color,
                            ));
                        }
                    }
                }
            },
        )
        .size(px(222.0))
    }

    fn render_left_panel(&self, t: &ThemePalette, cx: &mut Context<Self>) -> impl IntoElement {
        let primary_hover = t.primary_hover;
        let outline_hover = t.btn_outline_hover;
        let border_active = t.border_active;
        let primary = t.primary;
        let save_dir_display = self.server_info.save_dir.clone();
        let is_internet = self.server_info.is_internet_mode;
        let is_starting = self.tunnel_starting;
        let qr_badge_text = if is_internet {
            "🌐 Internet HTTPS"
        } else if is_starting {
            "⏳ Đang kết nối..."
        } else {
            "Mạng LAN"
        };
        let qr_desc_text = if is_internet {
            "Quét mã QR hoặc nhập link ngắn bên dưới trên điện thoại (4G/5G/Wi-Fi)"
        } else {
            "Quét mã QR hoặc gõ địa chỉ bên dưới trên trình duyệt điện thoại"
        };
        let qr_status_text = if let Some(ref msg) = self.tunnel_status_msg {
            msg.clone()
        } else {
            self.server_info.display_address()
        };
        let danger = t.danger;
        let danger_bg = t.danger_soft_bg;
        let danger_border = t.danger_soft_border;

        div()
            .id("left-panel-scroll")
            .w(px(368.0))
            .flex_shrink_0()
            .min_h_0()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .flex()
            .flex_col()
            .gap(px(14.0))
            // Card 1: QR Code
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .p(px(18.0))
                    .rounded(px(16.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .shadow_sm()
                    // Header
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .mb(px(4.0))
                            .child(
                                div()
                                    .text_size(px(16.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.text_main)
                                    .child("Mã QR Kết Nối"),
                            )
                            .child(
                                div()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .bg(if is_internet {
                                        t.primary_soft_bg
                                    } else {
                                        t.badge_live_bg
                                    })
                                    .border_1()
                                    .border_color(if is_internet {
                                        t.primary_soft_border
                                    } else {
                                        t.badge_live_border
                                    })
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if is_internet {
                                        t.primary
                                    } else {
                                        t.badge_live_text
                                    })
                                    .child(qr_badge_text),
                            ),
                    )
                    // Desc
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(t.text_muted)
                            .mb(px(14.0))
                            .child(qr_desc_text),
                    )
                    // QR Box (always white background for high-contrast scanning)
                    .child(
                        div()
                            .flex()
                            .justify_center()
                            .mb(px(16.0))
                            .child(
                                div()
                                    .size(px(250.0))
                                    .rounded(px(14.0))
                                    .bg(gpui::white())
                                    .border_1()
                                    .border_color(rgba(0x00000014))
                                    .shadow_md()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(self.render_qr_canvas()),
                            ),
                    )
                    // QR Toolbar
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("qr-address-pill")
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .h(px(38.0))
                                    .px(px(10.0))
                                    .rounded(px(12.0))
                                    .bg(t.bg_card_sub)
                                    .border_1()
                                    .border_color(if is_internet {
                                        t.primary_soft_border
                                    } else {
                                        t.border
                                    })
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.border_color(border_active))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.copy_link(cx);
                                    }))
                                    .child(
                                        div()
                                            .size(px(8.0))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(if is_internet { t.primary } else { t.success }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(if is_starting {
                                                t.text_muted
                                            } else if is_internet {
                                                t.primary
                                            } else {
                                                t.text_main
                                            })
                                            .truncate()
                                            .child(qr_status_text),
                                    ),
                            )
                            // Chỉ hiện nút làm mới link khi đang ở chế độ Internet
                            .when(is_internet, |el| {
                                el.child(
                                    div()
                                        .id("btn-refresh-qr")
                                        .size(px(38.0))
                                        .flex_shrink_0()
                                        .rounded(px(12.0))
                                        .bg(t.primary)
                                        .text_color(gpui::white())
                                        .text_size(px(16.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(primary_hover))
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.refresh_internet_tunnel(cx);
                                        }))
                                        .child("↻"),
                                )
                            }),
                    )
                    // Internet Mode (Cloudflare Quick Tunnel) Toggle Button
                    .child(
                        div()
                            .id("btn-toggle-internet")
                            .mt(px(10.0))
                            .w_full()
                            .py(px(8.0))
                            .px(px(12.0))
                            .rounded(px(10.0))
                            .border_1()
                            .bg(if is_internet {
                                danger_bg
                            } else if is_starting {
                                t.primary_soft_bg
                            } else {
                                t.btn_outline_bg
                            })
                            .border_color(if is_internet {
                                danger_border
                            } else if is_starting {
                                t.primary_soft_border
                            } else {
                                t.border
                            })
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if is_internet {
                                danger
                            } else if is_starting {
                                primary
                            } else {
                                t.text_main
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .hover(move |s| {
                                if is_internet {
                                    s.bg(rgba(0xef444438)).border_color(danger)
                                } else {
                                    s.bg(outline_hover).border_color(border_active)
                                }
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.toggle_internet_mode(cx);
                            }))
                            .child(if is_internet {
                                "🛑 Tắt chế độ Internet (Quay về LAN)"
                            } else if is_starting {
                                "⏳ Đang mở đường hầm Internet... (Bấm để hủy)"
                            } else {
                                "🌐 Bật chế độ Internet (Gửi khác mạng Wi-Fi)"
                            }),
                    ),
            )
            // Card 2: Save Directory Info
            .child(
                div()
                    .flex()
                    .flex_col()
                    .p(px(16.0))
                    .rounded(px(16.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .shadow_sm()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .min_w_0()
                            .child(div().text_size(px(22.0)).child("📁"))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(t.text_muted)
                                            .child("Thư mục lưu file nhận:"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.text_main)
                                            .truncate()
                                            .child(save_dir_display),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("btn-change-dir")
                                    .flex_1()
                                    .py(px(8.0))
                                    .px(px(10.0))
                                    .rounded(px(10.0))
                                    .bg(t.btn_outline_bg)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text_main)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(6.0))
                                    .cursor_pointer()
                                    .hover(move |s| {
                                        s.bg(outline_hover).border_color(border_active)
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.select_save_directory(cx);
                                    }))
                                    .child("✏️ Đổi thư mục"),
                            )
                            .child({
                                let soft_bg = t.primary_soft_bg;
                                let soft_border = t.primary_soft_border;
                                let glow = t.primary_glow;
                                div()
                                    .id("btn-open-dir")
                                    .flex_1()
                                    .py(px(8.0))
                                    .px(px(10.0))
                                    .rounded(px(10.0))
                                    .bg(soft_bg)
                                    .border_1()
                                    .border_color(soft_border)
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(primary)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(6.0))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(glow))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.open_save_directory(cx);
                                    }))
                                    .child("📂 Mở thư mục")
                            }),
                    ),
            )
    }

    fn render_share_card(&self, t: &ThemePalette, cx: &mut Context<Self>) -> impl IntoElement {
        let is_connected = self.active_peer.is_some();
        let peer_name = self
            .active_peer
            .as_ref()
            .map(|p| p.client_name.clone())
            .unwrap_or_default();
        let shared_count = format!("{} file", self.shared_files.len());
        let primary = t.primary;
        let primary_hover = t.primary_hover;
        let primary_glow = t.primary_glow;
        let danger = t.danger;
        let danger_bg = t.danger_soft_bg;

        div()
            .flex()
            .flex_col()
            .p(px(18.0))
            .rounded(px(16.0))
            .bg(t.bg_card)
            .border_1()
            .border_color(t.border)
            .shadow_sm()
            .flex_shrink_0()
            // Header
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pb(px(12.0))
                    .border_b_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(div().text_size(px(17.0)).child("📤"))
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.text_main)
                                    .child("Gửi file sang điện thoại"),
                            )
                            .child(
                                div()
                                    .px(px(9.0))
                                    .py(px(2.0))
                                    .rounded_full()
                                    .bg(t.primary_soft_bg)
                                    .border_1()
                                    .border_color(t.primary_soft_border)
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.primary)
                                    .child(shared_count),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-select-share-files")
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(10.0))
                            .bg(t.primary)
                            .text_color(gpui::white())
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .when(!is_connected, |el| el.opacity(0.45))
                            .cursor_pointer()
                            .when(is_connected, |el| el.hover(move |s| s.bg(primary_hover)))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.select_and_share_files(cx);
                            }))
                            .child("＋ Chọn file gửi"),
                    ),
            )
            // Dropzone container
            .child(
                div()
                    .id("share-dropzone")
                    .mt(px(10.0))
                    .min_h(px(96.0))
                    .max_h(px(155.0))
                    .p(px(10.0))
                    .rounded(px(12.0))
                    .border_2()
                    .border_dashed()
                    .border_color(t.border)
                    .bg(t.bg_card_sub)
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                        style.border_color(primary).bg(primary_glow)
                    })
                    .on_drop(cx.listener(|view, paths: &ExternalPaths, _, cx| {
                        let list: Vec<PathBuf> = paths.paths().to_vec();
                        view.share_paths(list, cx);
                    }))
                    .child(if !is_connected {
                        div()
                            .id("empty-share-disconnected")
                            .flex_1()
                            .min_h(px(74.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(px(3.0))
                            .child(div().text_size(px(22.0)).child("📱"))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text_main)
                                    .child("Chưa có thiết bị kết nối"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(t.text_muted)
                                    .child("Quét mã QR bằng điện thoại và kết nối để kích hoạt tính năng gửi file."),
                            )
                            .into_any_element()
                    } else if self.shared_files.is_empty() {
                        div()
                            .id("empty-share-connected")
                            .flex_1()
                            .min_h(px(74.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(px(3.0))
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.select_and_share_files(cx);
                            }))
                            .child(div().text_size(px(22.0)).child("📤"))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text_main)
                                    .child("Kéo & thả file vào đây hoặc bấm \"Chọn file gửi\""),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(t.text_muted)
                                    .child(format!(
                                        "File sẽ được gửi trực tiếp sang thiết bị: {}",
                                        peer_name
                                    )),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .w_full()
                            .children(self.shared_files.iter().map(|file| {
                                let meta = file_icon_meta(&file.filename);
                                let id = file.id.clone();
                                let row_id = SharedString::from(format!("shared-{}", file.id));
                                let rm_id = SharedString::from(format!("rm-shared-{}", file.id));
                                div()
                                    .id(row_id)
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(t.bg_card)
                                    .border_1()
                                    .border_color(t.border)
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .child(div().text_size(px(16.0)).child(meta.emoji))
                                            .child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(t.text_main)
                                                    .truncate()
                                                    .child(file.filename.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .text_color(t.text_muted)
                                                    .flex_shrink_0()
                                                    .child(format!("• {}", file.size_formatted)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id(rm_id)
                                            .px(px(7.0))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .text_size(px(12.5))
                                            .text_color(t.text_muted)
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(danger_bg).text_color(danger))
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.remove_shared_file(id.clone(), cx);
                                            }))
                                            .child("✕"),
                                    )
                            }))
                            .into_any_element()
                    }),
            )
    }

    fn render_received_card(&self, t: &ThemePalette, cx: &mut Context<Self>) -> impl IntoElement {
        let count_badge = format!("{} file", self.received_files.len());
        let total_bytes: u64 = self.received_files.iter().map(|f| f.size_bytes).sum();
        let total_mb = (total_bytes as f64) / (1024.0 * 1024.0);
        let total_size_label = format!("Tổng: {:.1} MB", total_mb);
        let has_files = !self.received_files.is_empty();
        let has_active_transfers = !self.active_transfers.is_empty();
        let active_transfer_label = format!("⬇️ Đang nhận {} file...", self.active_transfers.len());

        let danger = t.danger;
        let danger_bg = t.danger_soft_bg;
        let danger_border = t.danger_soft_border;
        let file_hover = t.file_hover_bg;
        let border_active = t.border_active;
        let outline_hover = t.btn_outline_hover;
        let primary = t.primary;
        let primary_soft = t.primary_soft_bg;

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .p(px(18.0))
            .rounded(px(16.0))
            .bg(t.bg_card)
            .border_1()
            .border_color(t.border)
            .shadow_sm()
            .overflow_hidden()
            // Header
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pb(px(12.0))
                    .border_b_1()
                    .border_color(t.border)
                    .flex_shrink_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(div().text_size(px(17.0)).child("📥"))
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.text_main)
                                    .child("File đã nhận từ điện thoại"),
                            )
                            .child(
                                div()
                                    .px(px(9.0))
                                    .py(px(2.0))
                                    .rounded_full()
                                    .bg(t.primary_soft_bg)
                                    .border_1()
                                    .border_color(t.primary_soft_border)
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.primary)
                                    .child(count_badge),
                            )
                            .when(has_active_transfers, |el| {
                                el.child(
                                    div()
                                        .px(px(9.0))
                                        .py(px(2.0))
                                        .rounded_full()
                                        .bg(t.badge_live_bg)
                                        .border_1()
                                        .border_color(t.badge_live_border)
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.badge_live_text)
                                        .child(active_transfer_label),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(t.text_muted)
                                    .child(total_size_label),
                            )
                            .when(has_files, |el| {
                                el.child(
                                    div()
                                        .id("btn-clear-received")
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(8.0))
                                        .border_1()
                                        .border_color(danger_border)
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(danger)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(danger_bg).border_color(danger))
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.prompt_clear_received(cx);
                                        }))
                                        .child("🗑️ Xóa danh sách"),
                                )
                            }),
                    ),
            )
            // Body: Empty state or Scrollable file list (bao gồm tiến trình đang nhận + file đã xong)
            .child(if !has_files && !has_active_transfers {
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .p(px(24.0))
                    .gap(px(8.0))
                    .child(div().text_size(px(44.0)).mb(px(4.0)).child("📲"))
                    .child(
                        div()
                            .text_size(px(17.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.text_main)
                            .child("Sẵn sàng nhận file từ điện thoại"),
                    )
                    .child(
                        div()
                            .max_w(px(390.0))
                            .text_center()
                            .text_size(px(13.0))
                            .text_color(t.text_muted)
                            .child("Khi điện thoại kết nối thành công, mọi file gửi sang sẽ được nhận tốc độ cao và lưu tự động vào thư mục theo ngày."),
                    )
                    .into_any_element()
            } else {
                div()
                    .id("received-files-scroll")
                    .flex_1()
                    .min_h_0()
                    .pt(px(12.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    // 1. Các file đang được truyền tới (real-time progress bar + tốc độ MB/s)
                    .children(self.active_transfers.iter().map(|tr| {
                        let meta = file_icon_meta(&tr.filename);
                        let row_id = SharedString::from(format!("incoming-{}", tr.transfer_id));
                        let pct_float = match tr.total_bytes {
                            Some(total) if total > 0 => {
                                ((tr.received_bytes as f32) / (total as f32)).clamp(0.0, 1.0)
                            }
                            _ => 0.0,
                        };
                        let pct_text = match tr.total_bytes {
                            Some(total) if total > 0 => {
                                format!("{}%", (pct_float * 100.0).round() as u32)
                            }
                            _ => "Đang nhận...".to_string(),
                        };
                        let bytes_text = match tr.total_bytes {
                            Some(total) if total > 0 => format!(
                                "{} / {}",
                                format_size(tr.received_bytes),
                                format_size(total)
                            ),
                            _ => format!("{} đã nhận", format_size(tr.received_bytes)),
                        };
                        let speed_text = if tr.speed_bytes_per_sec >= 1.0 {
                            format!("⚡ {}/s", format_size(tr.speed_bytes_per_sec as u64))
                        } else {
                            "⚡ Đang kết nối...".to_string()
                        };

                        div()
                            .id(row_id)
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .px(px(14.0))
                            .py(px(11.0))
                            .rounded(px(12.0))
                            .bg(t.primary_soft_bg)
                            .border_1()
                            .border_color(t.primary_soft_border)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(10.0))
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .size(px(34.0))
                                                    .rounded(px(9.0))
                                                    .bg(meta.bg)
                                                    .border_1()
                                                    .border_color(meta.border)
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(16.0))
                                                    .flex_shrink_0()
                                                    .child(meta.emoji),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .child(
                                                        div()
                                                            .text_size(px(13.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(t.text_main)
                                                            .truncate()
                                                            .child(tr.filename.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(8.0))
                                                            .text_size(px(11.5))
                                                            .text_color(t.text_muted)
                                                            .child(bytes_text)
                                                            .child("•")
                                                            .child(
                                                                div()
                                                                    .text_color(t.primary)
                                                                    .font_weight(FontWeight::SEMIBOLD)
                                                                    .child(speed_text),
                                                            ),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .px(px(9.0))
                                            .py(px(3.0))
                                            .rounded_full()
                                            .bg(t.primary)
                                            .text_color(gpui::white())
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::BOLD)
                                            .flex_shrink_0()
                                            .child(pct_text),
                                    ),
                            )
                            // Progress bar track
                            .child(
                                div()
                                    .w_full()
                                    .h(px(6.0))
                                    .rounded_full()
                                    .bg(t.border)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(pct_float))
                                            .rounded_full()
                                            .bg(t.primary),
                                    ),
                            )
                    }))
                    // 2. Các file đã nhận hoàn tất (mới nhất ở trên)
                    .children(self.received_files.iter().rev().map(|file| {
                        let meta = file_icon_meta(&file.filename);
                        let id_open = file.id.clone();
                        let id_reveal = file.id.clone();
                        let id_del = file.id.clone();
                        let row_id = SharedString::from(format!("recv-{}", file.id));
                        let open_id = SharedString::from(format!("open-{}", file.id));
                        let reveal_id = SharedString::from(format!("reveal-{}", file.id));
                        let del_id = SharedString::from(format!("del-{}", file.id));

                        div()
                            .id(row_id)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .px(px(14.0))
                            .py(px(10.0))
                            .rounded(px(12.0))
                            .bg(t.bg_card_sub)
                            .border_1()
                            .border_color(t.border)
                            .hover(move |s| s.bg(file_hover).border_color(border_active))
                            // Left: Icon + name & meta
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(12.0))
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .size(px(38.0))
                                            .rounded(px(10.0))
                                            .bg(meta.bg)
                                            .border_1()
                                            .border_color(meta.border)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(18.0))
                                            .flex_shrink_0()
                                            .child(meta.emoji),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(13.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(t.text_main)
                                                    .truncate()
                                                    .child(file.filename.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .text_size(px(11.5))
                                                    .text_color(t.text_muted)
                                                    .child(file.size_formatted.clone())
                                                    .child("•")
                                                    .child(file.received_at.clone()),
                                            ),
                                    ),
                            )
                            // Right: Actions
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .flex_shrink_0()
                                    .child(
                                        div()
                                            .id(open_id)
                                            .px(px(10.0))
                                            .py(px(5.0))
                                            .rounded(px(8.0))
                                            .bg(t.btn_outline_bg)
                                            .border_1()
                                            .border_color(t.border)
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.text_main)
                                            .cursor_pointer()
                                            .hover(move |s| {
                                                s.bg(outline_hover).border_color(border_active)
                                            })
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.open_received_file(id_open.clone(), cx);
                                            }))
                                            .child("Xem file"),
                                    )
                                    .child(
                                        div()
                                            .id(reveal_id)
                                            .size(px(30.0))
                                            .rounded(px(8.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(14.0))
                                            .text_color(t.text_muted)
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(primary_soft).text_color(primary))
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.reveal_received_file(id_reveal.clone(), cx);
                                            }))
                                            .child("📂"),
                                    )
                                    .child(
                                        div()
                                            .id(del_id)
                                            .size(px(30.0))
                                            .rounded(px(8.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(14.0))
                                            .text_color(t.text_muted)
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(danger_bg).text_color(danger))
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.delete_received_file(id_del.clone(), cx);
                                            }))
                                            .child("🗑️"),
                                    ),
                            )
                    }))
                    .into_any_element()
            })
    }

    fn render_pair_modal(
        &self,
        req: &PairRequestEvent,
        t: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let outline_hover = t.btn_outline_hover;
        let primary_hover = t.primary_hover;

        div()
            .id("pair-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(t.modal_backdrop)
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.0))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, _| {})
            .child(
                div()
                    .w(px(430.0))
                    .p(px(24.0))
                    .rounded(px(16.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    // Header
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(14.0))
                            .child(div().text_size(px(32.0)).child("📱"))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .text_size(px(17.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(t.text_main)
                                            .child("Yêu cầu kết nối thiết bị"),
                                    )
                                    .child(
                                        div()
                                            .px(px(9.0))
                                            .py(px(2.0))
                                            .rounded_full()
                                            .bg(t.primary_glow)
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.primary)
                                            .child(req.device_info.clone()),
                                    ),
                            ),
                    )
                    // User name box
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .px(px(14.0))
                            .py(px(12.0))
                            .rounded(px(12.0))
                            .bg(t.bg_card_sub)
                            .border_1()
                            .border_color(t.border)
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .text_color(t.text_muted)
                                    .child("Tên người dùng:"),
                            )
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.primary)
                                    .child(req.client_name.clone()),
                            ),
                    )
                    // Message
                    .child(
                        div()
                            .text_center()
                            .text_size(px(13.0))
                            .text_color(t.text_muted)
                            .child("Người dùng này muốn kết nối với máy tính để truyền nhận file 2 chiều. Bạn có đồng ý kết nối không?"),
                    )
                    // Actions
                    .child(
                        div()
                            .flex()
                            .gap(px(12.0))
                            .mt(px(4.0))
                            .child(
                                div()
                                    .id("btn-reject-pair")
                                    .flex_1()
                                    .py(px(10.0))
                                    .rounded(px(12.0))
                                    .bg(t.btn_outline_bg)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text_main)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(outline_hover))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.respond_pair_request(false, cx);
                                    }))
                                    .child("✕ Từ chối"),
                            )
                            .child(
                                div()
                                    .id("btn-accept-pair")
                                    .flex_1()
                                    .py(px(10.0))
                                    .rounded(px(12.0))
                                    .bg(t.primary)
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(gpui::white())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(primary_hover))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.respond_pair_request(true, cx);
                                    }))
                                    .child("✓ Đồng ý kết nối"),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_confirm_modal(
        &self,
        modal: &ConfirmModalState,
        t: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let outline_hover = t.btn_outline_hover;
        let danger_hover = t.danger_hover;

        div()
            .id("confirm-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(t.modal_backdrop)
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.0))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, _| {})
            .child(
                div()
                    .w(px(400.0))
                    .p(px(24.0))
                    .rounded(px(16.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.0))
                    .child(div().text_size(px(36.0)).child("⚠️"))
                    .child(
                        div()
                            .text_size(px(17.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.text_main)
                            .text_center()
                            .child(modal.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(t.text_muted)
                            .text_center()
                            .mb(px(8.0))
                            .child(modal.desc.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .id("btn-confirm-cancel")
                                    .flex_1()
                                    .py(px(10.0))
                                    .rounded(px(12.0))
                                    .bg(t.btn_outline_bg)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text_main)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(outline_hover))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.confirm_modal = None;
                                        cx.notify();
                                    }))
                                    .child("Hủy"),
                            )
                            .child(
                                div()
                                    .id("btn-confirm-ok")
                                    .flex_1()
                                    .py(px(10.0))
                                    .rounded(px(12.0))
                                    .bg(t.danger)
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(gpui::white())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(danger_hover))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.execute_confirm_modal(cx);
                                    }))
                                    .child(modal.confirm_text.clone()),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_update_progress_modal(
        &self,
        progress: &UpdateProgressModalState,
        t: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pct_float = match progress.total {
            Some(total) if total > 0 => ((progress.downloaded as f32) / (total as f32)).clamp(0.0, 1.0),
            _ => 0.0,
        };
        let pct_int = (pct_float * 100.0).round() as u32;
        let size_detail = match progress.total {
            Some(total) if total > 0 => {
                format!("{} / {}", format_size(progress.downloaded), format_size(total))
            }
            _ if progress.downloaded > 0 => format_size(progress.downloaded),
            _ => "Đang kết nối...".to_string(),
        };

        let outline_hover = t.btn_outline_hover;
        let primary_hover = t.primary_hover;
        let release_url = progress.release_url.clone();
        let has_error = progress.error.is_some();

        div()
            .id("update-progress-backdrop")
            .absolute()
            .inset_0()
            .bg(t.modal_backdrop)
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.0))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, _| {})
            .child(
                div()
                    .w(px(420.0))
                    .p(px(24.0))
                    .rounded(px(16.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(36.0))
                            .child(if has_error { "⚠️" } else { "🚀" }),
                    )
                    .child(
                        div()
                            .text_size(px(17.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.text_main)
                            .text_center()
                            .child(if has_error {
                                "Cập nhật thất bại".to_string()
                            } else {
                                format!("Đang cập nhật Vi Drop v{}...", progress.version)
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(t.text_muted)
                            .text_center()
                            .child(if let Some(ref err) = progress.error {
                                err.clone()
                            } else {
                                "Đang tải xuống phiên bản mới từ GitHub...".to_string()
                            }),
                    )
                    // Progress bar track
                    .child(
                        div()
                            .w_full()
                            .h(px(10.0))
                            .mt(px(8.0))
                            .rounded_full()
                            .bg(t.border)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(pct_float))
                                    .rounded_full()
                                    .bg(if has_error { t.danger } else { t.primary }),
                            ),
                    )
                    // Percentage & bytes row
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_muted)
                            .child(format!("{}%", pct_int))
                            .child(size_detail),
                    )
                    // Stage message
                    .child(
                        div()
                            .mt(px(4.0))
                            .text_size(px(12.5))
                            .text_color(t.text_dim)
                            .text_center()
                            .child(progress.stage.clone()),
                    )
                    // Error fallback actions
                    .when(has_error, |el| {
                        el.child(
                            div()
                                .flex()
                                .w_full()
                                .gap(px(10.0))
                                .mt(px(10.0))
                                .child(
                                    div()
                                        .id("btn-update-err-close")
                                        .flex_1()
                                        .py(px(9.0))
                                        .rounded(px(10.0))
                                        .bg(t.btn_outline_bg)
                                        .border_1()
                                        .border_color(t.border)
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.text_main)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(outline_hover))
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.update_progress = None;
                                            cx.notify();
                                        }))
                                        .child("Đóng"),
                                )
                                .child(
                                    div()
                                        .id("btn-update-err-manual")
                                        .flex_1()
                                        .py(px(9.0))
                                        .rounded(px(10.0))
                                        .bg(t.primary)
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(gpui::white())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(primary_hover))
                                        .on_click(move |_, _, cx| {
                                            cx.open_url(&release_url);
                                        })
                                        .child("Tải thủ công"),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }
}

impl Render for ViDropApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ThemePalette::for_mode(self.dark_mode);

        div()
            .id("vidrop-root")
            .relative()
            .size_full()
            .bg(t.bg_app)
            .text_color(t.text_main)
            .track_focus(&self.focus_handle)
            .on_action(|_: &CloseWindow, window, _| {
                window.remove_window();
            })
            // Hỗ trợ kéo thả file ở bất kỳ đâu trên cửa sổ ứng dụng
            .on_drop(cx.listener(|view, paths: &ExternalPaths, _, cx| {
                let list: Vec<PathBuf> = paths.paths().to_vec();
                view.share_paths(list, cx);
            }))
            .flex()
            .flex_col()
            .p(px(20.0))
            .gap(px(16.0))
            // 1. Header
            .child(self.render_header(&t, cx))
            // 2. Update Notification Banner (nếu có bản mới)
            .when_some(self.update_banner.clone(), |el, info| {
                el.child(self.render_update_banner(&info, &t, cx))
            })
            // 3. Main 2-column content
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .gap(px(18.0))
                    // Left column
                    .child(self.render_left_panel(&t, cx))
                    // Right column
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .gap(px(16.0))
                            .child(self.render_share_card(&t, cx))
                            .child(self.render_received_card(&t, cx)),
                    ),
            )
            // 4. Generic Confirmation Modal
            .when_some(self.confirm_modal.clone(), |el, modal| {
                el.child(self.render_confirm_modal(&modal, &t, cx))
            })
            // 5. Pair Request Confirmation Modal
            .when_some(self.pair_modal.clone(), |el, req| {
                el.child(self.render_pair_modal(&req, &t, cx))
            })
            // 6. OTA Update Progress Modal (ưu tiên cao nhất khi đang tải/cài đặt)
            .when_some(self.update_progress.clone(), |el, progress| {
                el.child(self.render_update_progress_modal(&progress, &t, cx))
            })
            // 7. Floating Toast Notification
            .when_some(self.toast_message.clone(), |el, msg| {
                el.child(
                    div()
                        .absolute()
                        .bottom(px(22.0))
                        .right(px(22.0))
                        .px(px(16.0))
                        .py(px(11.0))
                        .rounded(px(12.0))
                        .bg(t.toast_bg)
                        .border_1()
                        .border_color(t.border_active)
                        .text_color(t.toast_text)
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .shadow_lg()
                        .child(msg),
                )
            })
    }
}

struct FileIconMeta {
    emoji: &'static str,
    bg: Hsla,
    border: Hsla,
}

fn file_icon_meta(filename: &str) -> FileIconMeta {
    let ext = filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    match ext.as_str() {
        "mp4" | "mov" | "avi" | "mkv" | "webm" | "wmv" => FileIconMeta {
            emoji: "🎬",
            bg: rgba(0xa855f726).into(),
            border: rgba(0xa855f74d).into(),
        },
        "jpg" | "jpeg" | "png" | "heic" | "webp" | "gif" | "svg" | "bmp" => FileIconMeta {
            emoji: "🖼️",
            bg: rgba(0x10b98126).into(),
            border: rgba(0x10b9814d).into(),
        },
        "mp3" | "m4a" | "wav" | "aac" | "flac" | "ogg" => FileIconMeta {
            emoji: "🎵",
            bg: rgba(0xf43f5e26).into(),
            border: rgba(0xf43f5e4d).into(),
        },
        "zip" | "rar" | "7z" | "tar" | "gz" => FileIconMeta {
            emoji: "📦",
            bg: rgba(0xf59e0b26).into(),
            border: rgba(0xf59e0b4d).into(),
        },
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "csv" | "md" => {
            FileIconMeta {
                emoji: "📄",
                bg: rgba(0x0284c726).into(),
                border: rgba(0x0284c74d).into(),
            }
        }
        _ => FileIconMeta {
            emoji: "📁",
            bg: rgba(0x64748b26).into(),
            border: rgba(0x64748b4d).into(),
        },
    }
}
