use async_channel::Sender;
use chrono::Local;
use qrcode::{Color, QrCode};
use rand::{Rng, distributions::Alphanumeric};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::Instant;
use tokio::sync::{broadcast, oneshot};

#[derive(Clone, Debug)]
pub struct QrMatrix {
    pub size: usize,
    pub dark: Vec<bool>,
}

impl QrMatrix {
    pub fn from_url(url: &str) -> Result<Self, String> {
        let code = QrCode::new(url.as_bytes()).map_err(|e| format!("QR code error: {}", e))?;
        let size = code.width();
        let mut dark = Vec::with_capacity(size * size);
        for y in 0..size {
            for x in 0..size {
                dark.push(code[(x, y)] == Color::Dark);
            }
        }
        Ok(Self { size, dark })
    }

    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        self.dark.get(y * self.size + x).copied().unwrap_or(false)
    }
}

#[derive(Clone, Debug)]
pub struct ServerInfo {
    pub local_ip: String,
    pub port: u16,
    pub url: String,
    pub qr_matrix: QrMatrix,
    pub save_dir: String,
    pub is_internet_mode: bool,
    pub public_url: Option<String>,
    pub short_url: Option<String>,
}

impl ServerInfo {
    /// Link ngắn gọn nhất để người dùng copy hoặc gửi tin nhắn
    pub fn copy_url(&self) -> &str {
        self.short_url.as_deref().unwrap_or(&self.url)
    }

    /// Chuỗi ngắn gọn để hiển thị trực tiếp trên giao diện (dễ gõ tay trên điện thoại)
    pub fn display_address(&self) -> String {
        if let Some(ref s) = self.short_url {
            s.trim_start_matches("https://")
                .trim_start_matches("http://")
                .to_string()
        } else if let Some(ref p) = self.public_url {
            p.trim_start_matches("https://")
                .trim_start_matches("http://")
                .to_string()
        } else {
            format!("{}:{}", self.local_ip, self.port)
        }
    }
}

#[derive(Debug)]
pub struct ChunkedUploadSession {
    pub transfer_id: String,
    pub raw_filename: String,
    pub final_filename: String,
    pub destination_path: PathBuf,
    pub received_bytes: u64,
    pub total_size: u64,
    pub started_at: Instant,
    pub last_emit: Instant,
    pub window_bytes: u64,
    pub smoothed_speed: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReceivedFile {
    pub id: String,
    pub filename: String,
    pub original_name: String,
    pub size_bytes: u64,
    pub size_formatted: String,
    pub received_at: String,
    pub path: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConnectedPeer {
    pub session_id: String,
    pub client_name: String,
    pub device_info: String,
    pub connected_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SharedFileForMobile {
    pub id: String,
    pub filename: String,
    pub path: String,
    pub size_bytes: u64,
    pub size_formatted: String,
    pub added_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairRequestInput {
    pub client_name: String,
    pub device_info: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairRequestEvent {
    pub request_id: String,
    pub client_name: String,
    pub device_info: String,
    pub requested_at: String,
}

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub version: String,
    pub body: Option<String>,
    pub release_url: String,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub asset_size: Option<u64>,
    pub checksum_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct IncomingTransfer {
    pub transfer_id: String,
    pub filename: String,
    pub received_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bytes_per_sec: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MobileSseEvent {
    SharedFiles { files: Vec<SharedFileForMobile> },
    Disconnected { message: String },
}

#[derive(Debug, Clone)]
pub enum UiEvent {
    TokenRefreshed(ServerInfo),
    PairRequest(PairRequestEvent),
    PairRequestCancelled { request_id: String },
    PeerConnected(ConnectedPeer),
    PeerDisconnected,
    UploadProgress(IncomingTransfer),
    UploadFinished { transfer_id: String },
    FileReceived(ReceivedFile),
    ReceivedFilesReset,
    SharedFilesUpdated(Vec<SharedFileForMobile>),
    SaveDirectoryChanged(String),
    UpdateAvailable(UpdateInfo),
    UpdateProgress {
        downloaded: u64,
        total: Option<u64>,
        stage: String,
    },
    UpdateFailed(String),
    TunnelStatus(String),
    TunnelReady(ServerInfo),
    TunnelStopped {
        info: ServerInfo,
        error: Option<String>,
    },
}

pub struct AppState {
    pub port: u16,
    pub local_ip: RwLock<String>,
    pub tunnel_url: RwLock<Option<String>>,
    pub short_url: RwLock<Option<String>>,
    pub save_dir: RwLock<PathBuf>,
    pub received_files: RwLock<Vec<ReceivedFile>>,
    pub ui_tx: Sender<UiEvent>,
    pub mobile_tx: broadcast::Sender<MobileSseEvent>,
    pub active_peer: RwLock<Option<ConnectedPeer>>,
    pub pending_pair: Mutex<Option<(String, String, oneshot::Sender<bool>)>>,
    pub shared_to_mobile: RwLock<Vec<SharedFileForMobile>>,
    pub chunked_uploads: Mutex<HashMap<String, ChunkedUploadSession>>,
}

impl AppState {
    pub fn new(ui_tx: Sender<UiEvent>, port: u16, local_ip: String, save_dir: PathBuf) -> Self {
        let (mobile_tx, _) = broadcast::channel(64);
        Self {
            port,
            local_ip: RwLock::new(local_ip),
            tunnel_url: RwLock::new(None),
            short_url: RwLock::new(None),
            save_dir: RwLock::new(save_dir),
            received_files: RwLock::new(Vec::new()),
            ui_tx,
            mobile_tx,
            active_peer: RwLock::new(None),
            pending_pair: Mutex::new(None),
            shared_to_mobile: RwLock::new(Vec::new()),
            chunked_uploads: Mutex::new(HashMap::new()),
        }
    }

    pub fn emit(&self, event: UiEvent) {
        let _ = self.ui_tx.try_send(event);
    }

    pub fn notify_mobile(&self, event: MobileSseEvent) {
        let _ = self.mobile_tx.send(event);
    }

    pub fn get_server_info(&self) -> Result<ServerInfo, String> {
        let local_ip = self.local_ip.read().unwrap().clone();
        let public_url = self.tunnel_url.read().unwrap().clone();
        let short_url = self.short_url.read().unwrap().clone();
        let (url, is_internet_mode) = if let Some(ref base) = public_url {
            (base.trim_end_matches('/').to_string(), true)
        } else {
            (format!("http://{}:{}", local_ip, self.port), false)
        };
        let qr_matrix = QrMatrix::from_url(&url)?;
        let save_dir = self.save_dir.read().unwrap().to_string_lossy().to_string();

        Ok(ServerInfo {
            local_ip,
            port: self.port,
            url,
            qr_matrix,
            save_dir,
            is_internet_mode,
            public_url,
            short_url,
        })
    }

    pub fn set_tunnel_url(
        &self,
        public_url: Option<String>,
        short_url: Option<String>,
    ) -> Result<ServerInfo, String> {
        {
            let mut lock = self.tunnel_url.write().unwrap();
            *lock = public_url;
        }
        {
            let mut short_lock = self.short_url.write().unwrap();
            *short_lock = short_url;
        }
        self.get_server_info()
    }

    pub fn check_and_update_local_ip(&self) -> Option<ServerInfo> {
        let detected = local_ip_address::local_ip().ok()?.to_string();
        let changed = {
            let mut ip_lock = self.local_ip.write().unwrap();
            if *ip_lock != detected {
                *ip_lock = detected;
                true
            } else {
                false
            }
        };

        if changed {
            if let Ok(info) = self.get_server_info() {
                self.emit(UiEvent::TokenRefreshed(info.clone()));
                return Some(info);
            }
        }
        None
    }

    pub fn is_active_session(&self, session_id: &str) -> bool {
        if session_id.is_empty() {
            return false;
        }
        if let Some(peer) = self.active_peer.read().unwrap().as_ref() {
            peer.session_id == session_id
        } else {
            false
        }
    }

    pub fn disconnect_active_peer(&self) {
        let had_peer = {
            let mut active = self.active_peer.write().unwrap();
            active.take().is_some()
        };
        // Reset toàn bộ trạng thái hiện có trên 2 thiết bị
        {
            let mut shared = self.shared_to_mobile.write().unwrap();
            shared.clear();
        }
        {
            let mut received = self.received_files.write().unwrap();
            received.clear();
        }
        {
            let mut chunked = self.chunked_uploads.lock().unwrap();
            chunked.clear();
        }
        self.emit(UiEvent::SharedFilesUpdated(Vec::new()));
        self.emit(UiEvent::ReceivedFilesReset);
        if had_peer {
            self.notify_mobile(MobileSseEvent::Disconnected {
                message: "Máy tính đã ngắt kết nối phiên làm việc này.".to_string(),
            });
            self.emit(UiEvent::PeerDisconnected);
        }
    }

    pub fn respond_pair_request(&self, request_id: &str, accept: bool) -> Result<(), String> {
        let mut pending = self.pending_pair.lock().unwrap();
        if let Some((req_id, _, tx)) = pending.take() {
            if req_id == request_id {
                let _ = tx.send(accept);
                return Ok(());
            }
        }
        Err("Không tìm thấy yêu cầu kết nối hoặc đã hết thời gian chờ".to_string())
    }

    pub fn share_file_paths(
        &self,
        paths: Vec<PathBuf>,
    ) -> Result<(Vec<SharedFileForMobile>, usize), String> {
        // Chỉ cho phép chia sẻ khi có thiết bị đang kết nối
        if self.active_peer.read().unwrap().is_none() {
            return Err(
                "Chưa có điện thoại nào kết nối. Vui lòng kết nối thiết bị trước khi gửi file."
                    .to_string(),
            );
        }

        let mut all_files = Vec::new();
        for path in paths {
            collect_files_recursive(&path, &mut all_files);
        }

        let mut new_shared = Vec::new();
        for path in all_files {
            if let Ok(meta) = std::fs::metadata(&path) {
                if meta.is_file() {
                    let filename = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file.bin")
                        .to_string();
                    let size_bytes = meta.len();
                    let item = SharedFileForMobile {
                        id: generate_random_token()[0..10].to_string(),
                        filename,
                        path: path.to_string_lossy().to_string(),
                        size_bytes,
                        size_formatted: format_size(size_bytes),
                        added_at: Local::now().format("%H:%M:%S").to_string(),
                    };
                    new_shared.push(item);
                }
            }
        }

        let added_count = new_shared.len();
        {
            let mut shared = self.shared_to_mobile.write().unwrap();
            shared.extend(new_shared);
        }

        let updated = self.shared_to_mobile.read().unwrap().clone();
        self.emit(UiEvent::SharedFilesUpdated(updated.clone()));
        self.notify_mobile(MobileSseEvent::SharedFiles {
            files: updated.clone(),
        });
        Ok((updated, added_count))
    }

    pub fn remove_shared_file(&self, id: &str) -> Vec<SharedFileForMobile> {
        let mut shared = self.shared_to_mobile.write().unwrap();
        shared.retain(|f| f.id != id);
        let updated = shared.clone();
        drop(shared);
        self.emit(UiEvent::SharedFilesUpdated(updated.clone()));
        self.notify_mobile(MobileSseEvent::SharedFiles {
            files: updated.clone(),
        });
        updated
    }

    pub fn delete_received_file(&self, id: &str) -> Vec<ReceivedFile> {
        let mut files = self.received_files.write().unwrap();
        files.retain(|f| f.id != id);
        files.clone()
    }

    pub fn clear_received_files(&self) -> Vec<ReceivedFile> {
        let mut files = self.received_files.write().unwrap();
        files.clear();
        Vec::new()
    }

    pub fn set_save_directory(&self, path_buf: PathBuf) -> Result<String, String> {
        if !path_buf.exists() {
            std::fs::create_dir_all(&path_buf)
                .map_err(|e| format!("Không thể tạo thư mục: {}", e))?;
        }
        let canonical = path_buf.canonicalize().unwrap_or(path_buf);
        let path_str = canonical.to_string_lossy().to_string();
        {
            let mut save_lock = self.save_dir.write().unwrap();
            *save_lock = canonical;
        }
        self.emit(UiEvent::SaveDirectoryChanged(path_str.clone()));
        Ok(path_str)
    }

    pub fn current_save_dir(&self) -> PathBuf {
        self.save_dir.read().unwrap().clone()
    }

    pub fn find_received_path(&self, id: &str) -> Result<PathBuf, String> {
        let files = self.received_files.read().unwrap();
        let file = files
            .iter()
            .find(|f| f.id == id)
            .ok_or_else(|| "Không tìm thấy file trong danh sách".to_string())?;
        let path = PathBuf::from(&file.path);
        if !path.exists() {
            return Err(
                "File không còn tồn tại trên ổ đĩa (có thể đã bị xóa hoặc di chuyển)".to_string(),
            );
        }
        Ok(path)
    }
}

pub fn collect_files_recursive(path: &Path, acc: &mut Vec<PathBuf>) {
    if path.is_file() {
        acc.push(path.to_path_buf());
    } else if path.is_dir() {
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                let sub_path = entry.path();
                if sub_path.is_file() {
                    acc.push(sub_path);
                } else if sub_path.is_dir() {
                    collect_files_recursive(&sub_path, acc);
                }
            }
        }
    }
}

pub fn generate_random_token() -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(32)
        .map(char::from)
        .collect()
}

pub fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;

    if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

pub fn percent_encode(s: &str) -> String {
    let mut encoded = String::new();
    for byte in s.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            _ => {
                encoded.push_str(&format!("%{:02X}", byte));
            }
        }
    }
    encoded
}

pub fn sanitize_filename(raw_name: &str) -> String {
    // 1. Extract purely the file name component to prevent path traversal
    let file_name = Path::new(raw_name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unnamed_file");

    // 2. Remove illegal/dangerous characters
    let mut safe: String = file_name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();

    // 3. Prevent leading dots (hidden files on Unix) or empty names
    safe = safe.trim_start_matches('.').trim().to_string();
    if safe.is_empty() {
        safe = "file.bin".to_string();
    }

    // 4. Prepend timestamp YYYYMMDD_HHMMSS_ to prevent overwriting
    let timestamp = Local::now().format("%Y%m%d_%H%M%S_").to_string();
    format!("{}{}", timestamp, safe)
}

pub fn current_date_folder_name() -> String {
    Local::now().format("%d-%m-%Y").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_filename_traversal() {
        let input = "../../../etc/passwd";
        let sanitized = sanitize_filename(input);
        assert!(!sanitized.contains('/'));
        assert!(!sanitized.contains('\\'));
        assert!(sanitized.ends_with("_passwd"));
    }

    #[test]
    fn test_sanitize_filename_special_chars() {
        let input = "video:test*file?1.mp4";
        let sanitized = sanitize_filename(input);
        assert!(!sanitized.contains(':'));
        assert!(!sanitized.contains('*'));
        assert!(!sanitized.contains('?'));
        assert!(sanitized.ends_with("_video_test_file_1.mp4"));
    }

    #[test]
    fn test_sanitize_filename_empty() {
        let input = "...";
        let sanitized = sanitize_filename(input);
        assert!(sanitized.ends_with("_file.bin"));
    }

    #[test]
    fn test_qr_matrix_generation() {
        let url = "http://192.168.1.100:8787/?token=abcdefghijklmnopqrstuvwxyz123456";
        let qr = QrMatrix::from_url(url).expect("QR generation failed");
        assert!(qr.size >= 21);
        assert_eq!(qr.dark.len(), qr.size * qr.size);
        // Finder pattern top-left corner is always dark
        assert!(qr.is_dark(0, 0));
    }

    #[test]
    fn test_format_size() {
        assert_eq!(format_size(500), "500 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1024 * 1024 * 15), "15.0 MB");
        assert_eq!(format_size(1024 * 1024 * 1024 * 2), "2.00 GB");
    }

    #[test]
    fn test_percent_encode() {
        let input = "Báo cáo tài chính 2026.pdf";
        let encoded = percent_encode(input);
        assert!(encoded.contains('%'));
        assert!(!encoded.contains(' '));
    }

    #[test]
    fn test_token_randomness() {
        let t1 = generate_random_token();
        let t2 = generate_random_token();
        assert_eq!(t1.len(), 32);
        assert_eq!(t2.len(), 32);
        assert_ne!(t1, t2);
    }

    #[test]
    fn test_pair_channel() {
        let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
        tx.send(true).unwrap();
        let approved = rx.blocking_recv().unwrap();
        assert!(approved);
    }

    #[test]
    fn test_current_date_folder_name_format() {
        let folder = current_date_folder_name();
        let parts: Vec<&str> = folder.split('-').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].len(), 2);
        assert_eq!(parts[1].len(), 2);
        assert_eq!(parts[2].len(), 4);
    }

    #[test]
    fn test_save_dir_rwlock() {
        let (tx, _rx) = async_channel::unbounded();
        let state = AppState::new(tx, 8787, "127.0.0.1".into(), PathBuf::from("/tmp"));
        let new_dir = std::env::temp_dir().join("vidrop_gpui_test_dir");
        let res = state.set_save_directory(new_dir.clone());
        assert!(res.is_ok());
        assert!(state.current_save_dir().ends_with("vidrop_gpui_test_dir"));
        let _ = std::fs::remove_dir(&new_dir);
    }

    #[test]
    fn test_share_requires_active_peer() {
        let (tx, _rx) = async_channel::unbounded();
        let state = AppState::new(tx, 8787, "127.0.0.1".into(), PathBuf::from("/tmp"));
        let res = state.share_file_paths(vec![PathBuf::from("/tmp/nonexistent")]);
        assert!(res.is_err());
    }
}
