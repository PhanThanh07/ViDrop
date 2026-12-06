use crate::state::{
    AppState, ConnectedPeer, PairRequestEvent, PairRequestInput, ReceivedFile, UiEvent,
    current_date_folder_name, format_size, generate_random_token, percent_encode,
    sanitize_filename,
};
use axum::{
    Router,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State},
    http::{
        StatusCode,
        header::{CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE},
    },
    response::{Html, IntoResponse, Json, Response},
    routing::{get, post},
};
use chrono::Local;
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::oneshot;
use tower_http::cors::CorsLayer;

const MOBILE_HTML: &str = include_str!("mobile.html");

#[derive(Deserialize)]
struct AuthQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
struct AuthSessionQuery {
    token: Option<String>,
    session_id: Option<String>,
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(handle_web_root))
        .route("/check-peer", get(handle_check_peer))
        .route("/pair-request", post(handle_pair_request))
        .route("/session-status", get(handle_session_status))
        .route("/disconnect-session", post(handle_disconnect_session))
        .route("/download-file/:file_id", get(handle_download_file))
        .route(
            "/upload",
            post(handle_upload).layer(DefaultBodyLimit::disable()),
        )
        .layer(CorsLayer::permissive())
        .with_state(state)
}

async fn handle_web_root(
    Query(query): Query<AuthQuery>,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    if !state.is_token_valid(query.token.as_deref()) {
        let expired_html = r#"<!DOCTYPE html>
<html lang="vi">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>Mã QR không hợp lệ - Vi Drop</title>
  <style>
    body { background: #0f172a; color: #f8fafc; font-family: -apple-system, sans-serif; display: flex; align-items: center; justify-content: center; min-height: 100vh; margin: 0; padding: 20px; text-align: center; }
    .card { background: #1e293b; border: 1px solid #334155; border-radius: 16px; padding: 2rem; max-width: 420px; box-shadow: 0 10px 25px rgba(0,0,0,0.5); }
    h1 { color: #f87171; font-size: 1.4rem; margin-bottom: 0.75rem; }
    p { color: #94a3b8; font-size: 0.95rem; line-height: 1.5; }
    .icon { font-size: 3.5rem; margin-bottom: 1rem; }
    .badge { display: inline-block; background: rgba(239, 68, 68, 0.2); border: 1px solid rgba(239, 68, 68, 0.4); color: #fca5a5; padding: 0.3rem 0.8rem; border-radius: 9999px; font-size: 0.8rem; margin-bottom: 1rem; }
  </style>
</head>
<body>
  <div class="card">
    <div class="icon">❌</div>
    <div class="badge">Mã QR không khớp</div>
    <h1>Liên kết không hợp lệ</h1>
    <p>Mã QR hoặc liên kết truy cập này không khớp với mã hiện tại trên màn hình máy tính.</p>
    <p style="margin-top: 1rem; color: #38bdf8; font-weight: 500;">Vui lòng quét lại mã QR mới hiển thị trên ứng dụng Vi Drop máy tính.</p>
  </div>
</body>
</html>"#;
        return (StatusCode::FORBIDDEN, Html(expired_html.to_string()));
    }

    (StatusCode::OK, Html(MOBILE_HTML.to_string()))
}

async fn handle_check_peer(
    Query(query): Query<AuthQuery>,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let is_valid = state.is_token_valid(query.token.as_deref());
    if !is_valid {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "valid": false,
                "busy": false,
                "message": "Mã QR đã hết hạn hoặc không hợp lệ"
            })),
        );
    }

    let active = state.active_peer.read().unwrap();
    if let Some(peer) = active.as_ref() {
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "valid": true,
                "busy": true,
                "active_peer_name": peer.client_name,
                "device_info": peer.device_info
            })),
        )
    } else {
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "valid": true,
                "busy": false,
                "active_peer_name": null
            })),
        )
    }
}

async fn handle_pair_request(
    Query(query): Query<AuthQuery>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<PairRequestInput>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !state.is_token_valid(query.token.as_deref()) {
        return Err((
            StatusCode::FORBIDDEN,
            "Mã QR hoặc liên kết không hợp lệ. Vui lòng quét lại mã hiển thị trên máy tính."
                .to_string(),
        ));
    }

    let client_name = payload.client_name.trim().to_string();
    if client_name.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Vui lòng nhập tên người dùng để kết nối.".to_string(),
        ));
    }

    // Kiểm tra máy tính có đang bận với thiết bị khác không
    {
        let active = state.active_peer.read().unwrap();
        if let Some(current_peer) = active.as_ref() {
            return Err((
                StatusCode::CONFLICT,
                format!(
                    "Máy tính đang bận kết nối với '{}'. Vui lòng đợi đến khi phiên kết thúc.",
                    current_peer.client_name
                ),
            ));
        }
    }

    let device_info = payload
        .device_info
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Thiết bị di động".to_string());

    let request_id = generate_random_token()[0..12].to_string();
    let (tx, rx) = oneshot::channel::<bool>();

    {
        let mut pending = state.pending_pair.lock().unwrap();
        *pending = Some((request_id.clone(), client_name.clone(), tx));
    }

    // Phát sự kiện tới giao diện GPUI desktop để bật cửa sổ lên trước và hỏi xác nhận
    let event = PairRequestEvent {
        request_id: request_id.clone(),
        client_name: client_name.clone(),
        device_info: device_info.clone(),
        requested_at: Local::now().format("%H:%M:%S").to_string(),
    };
    state.emit(UiEvent::PairRequest(event));

    // Chờ người dùng máy tính phản hồi trong tối đa 60 giây
    match tokio::time::timeout(std::time::Duration::from_secs(60), rx).await {
        Ok(Ok(true)) => {
            let session_id = generate_random_token();
            let peer = ConnectedPeer {
                session_id: session_id.clone(),
                client_name: client_name.clone(),
                device_info: device_info.clone(),
                connected_at: Local::now().format("%H:%M:%S").to_string(),
            };

            // Dọn sạch danh sách file gửi và nhận cũ khi kết nối thiết bị mới
            {
                let mut shared = state.shared_to_mobile.write().unwrap();
                shared.clear();
            }
            {
                let mut received = state.received_files.write().unwrap();
                received.clear();
            }
            state.emit(UiEvent::SharedFilesUpdated(Vec::new()));
            state.emit(UiEvent::ReceivedFilesReset);

            {
                let mut active = state.active_peer.write().unwrap();
                *active = Some(peer.clone());
            }

            state.emit(UiEvent::PeerConnected(peer));

            Ok(Json(serde_json::json!({
                "accepted": true,
                "session_id": session_id,
                "client_name": client_name,
            })))
        }
        Ok(Ok(false)) => Err((
            StatusCode::FORBIDDEN,
            "Máy tính đã từ chối yêu cầu kết nối của bạn.".to_string(),
        )),
        Ok(Err(_)) => Err((StatusCode::GONE, "Yêu cầu kết nối đã bị hủy.".to_string())),
        Err(_) => {
            {
                let mut pending = state.pending_pair.lock().unwrap();
                if let Some((ref req_id, _, _)) = *pending {
                    if req_id == &request_id {
                        *pending = None;
                    }
                }
            }
            state.emit(UiEvent::PairRequestCancelled { request_id });
            Err((
                StatusCode::REQUEST_TIMEOUT,
                "Quá thời gian chờ máy tính phản hồi (60 giây).".to_string(),
            ))
        }
    }
}

async fn handle_session_status(
    Query(query): Query<AuthSessionQuery>,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let session_id = query.session_id.as_deref().unwrap_or("");
    let is_connected = state.is_active_session(session_id);

    if !is_connected {
        return Json(serde_json::json!({
            "connected": false,
            "message": "Không có kết nối nào đang hoạt động hoặc máy tính đã ngắt kết nối."
        }));
    }

    let active_name = state
        .active_peer
        .read()
        .unwrap()
        .as_ref()
        .map(|p| p.client_name.clone())
        .unwrap_or_default();

    let shared_files = state.shared_to_mobile.read().unwrap().clone();

    Json(serde_json::json!({
        "connected": true,
        "client_name": active_name,
        "shared_files": shared_files
    }))
}

async fn handle_disconnect_session(
    Query(query): Query<AuthSessionQuery>,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let session_id = query.session_id.as_deref().unwrap_or("");
    let is_valid = state.is_active_session(session_id);

    if is_valid {
        state.disconnect_active_peer();
        Json(serde_json::json!({ "status": "disconnected" }))
    } else {
        Json(serde_json::json!({ "status": "already_disconnected" }))
    }
}

async fn handle_upload(
    Query(query): Query<AuthSessionQuery>,
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !state.is_token_valid(query.token.as_deref()) {
        return Err((
            StatusCode::FORBIDDEN,
            "Phiên làm việc đã hết hạn hoặc token không hợp lệ. Vui lòng quét lại mã QR trên máy tính.".to_string(),
        ));
    }

    let session_id = query.session_id.as_deref().unwrap_or("");
    if !state.is_active_session(session_id) {
        return Err((
            StatusCode::FORBIDDEN,
            "Thiết bị chưa được kết nối hoặc đã bị máy tính ngắt kết nối.".to_string(),
        ));
    }

    let mut saved_files = Vec::new();
    let base_dir = state.save_dir.read().unwrap().clone();
    let daily_dir = base_dir.join(current_date_folder_name());
    tokio::fs::create_dir_all(&daily_dir).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Không thể tạo thư mục lưu theo ngày: {}", e),
        )
    })?;

    while let Some(mut field) = multipart.next_field().await.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            format!("Lỗi đọc multipart data: {}", e),
        )
    })? {
        let raw_filename = field
            .file_name()
            .unwrap_or("unnamed_file")
            .to_string();

        let final_filename = sanitize_filename(&raw_filename);
        let destination_path = daily_dir.join(&final_filename);

        use tokio::io::AsyncWriteExt;
        let mut out_file = tokio::fs::File::create(&destination_path)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Không thể tạo file lưu trữ trên đĩa: {}", e),
                )
            })?;

        let mut total_bytes: u64 = 0;
        while let Some(chunk) = field.chunk().await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Lỗi nhận chunk dữ liệu: {}", e),
            )
        })? {
            total_bytes += chunk.len() as u64;
            out_file.write_all(&chunk).await.map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Lỗi ghi dữ liệu vào ổ cứng: {}", e),
                )
            })?;
        }

        out_file.flush().await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Lỗi đồng bộ dữ liệu vào ổ cứng: {}", e),
            )
        })?;

        let received = ReceivedFile {
            id: generate_random_token()[0..8].to_string(),
            filename: final_filename,
            original_name: raw_filename,
            size_bytes: total_bytes,
            size_formatted: format_size(total_bytes),
            received_at: Local::now().format("%H:%M:%S").to_string(),
            path: destination_path.to_string_lossy().to_string(),
        };

        state.received_files.write().unwrap().push(received.clone());
        state.emit(UiEvent::FileReceived(received.clone()));

        saved_files.push(received);
    }

    Ok(Json(serde_json::json!({
        "status": "success",
        "files": saved_files
    })))
}

async fn handle_download_file(
    AxumPath(file_id): AxumPath<String>,
    Query(query): Query<AuthSessionQuery>,
    State(state): State<Arc<AppState>>,
) -> Result<Response, (StatusCode, String)> {
    if !state.is_token_valid(query.token.as_deref()) {
        return Err((
            StatusCode::FORBIDDEN,
            "Token không hợp lệ hoặc đã hết hạn".to_string(),
        ));
    }

    let session_id = query.session_id.as_deref().unwrap_or("");
    if !state.is_active_session(session_id) {
        return Err((
            StatusCode::FORBIDDEN,
            "Phiên kết nối không hợp lệ hoặc đã kết thúc".to_string(),
        ));
    }

    let (file_path, filename) = {
        let shared = state.shared_to_mobile.read().unwrap();
        let item = shared.iter().find(|f| f.id == file_id).ok_or((
            StatusCode::NOT_FOUND,
            "File không tồn tại trong danh sách chia sẻ".to_string(),
        ))?;
        (PathBuf::from(&item.path), item.filename.clone())
    };

    if !file_path.exists() {
        return Err((
            StatusCode::NOT_FOUND,
            "File không còn tồn tại trên máy tính".to_string(),
        ));
    }

    let file = tokio::fs::File::open(&file_path).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Không thể mở file: {}", e),
        )
    })?;

    let metadata = file.metadata().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Không thể đọc thông tin file: {}", e),
        )
    })?;
    let file_size = metadata.len();

    let stream = tokio_util::io::ReaderStream::new(file);
    let body = Body::from_stream(stream);

    let ascii_fallback = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let encoded_filename = percent_encode(&filename);
    let disposition = format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        ascii_fallback, encoded_filename
    );

    let response = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/octet-stream")
        .header(CONTENT_DISPOSITION, disposition)
        .header(CONTENT_LENGTH, file_size.to_string())
        .body(body)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(response)
}
