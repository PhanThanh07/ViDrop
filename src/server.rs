use crate::state::{
    AppState, ChunkedUploadSession, ConnectedPeer, IncomingTransfer, MobileSseEvent,
    PairRequestEvent, PairRequestInput, ReceivedFile, UiEvent, current_date_folder_name,
    format_size, generate_random_token, percent_encode, sanitize_filename,
};
use axum::{
    Router,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State},
    http::{
        HeaderMap, HeaderName, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, PRAGMA},
    },
    response::{
        Html, IntoResponse, Json, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use chrono::Local;
use futures_util::StreamExt;
use futures_util::stream::{self, Stream};
use serde::Deserialize;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, oneshot};
use tower_http::cors::CorsLayer;

const MOBILE_HTML: &str = include_str!("mobile.html");

#[derive(Deserialize)]
struct SessionQuery {
    session_id: Option<String>,
}

#[derive(Deserialize)]
struct UploadQuery {
    session_id: Option<String>,
    sizes: Option<String>,
}

#[derive(Deserialize)]
struct ChunkUploadQuery {
    session_id: Option<String>,
    upload_id: String,
    filename: String,
    chunk_index: usize,
    total_chunks: usize,
    total_size: u64,
}

/// RAII guard đảm bảo luôn phát sự kiện UploadFinished kể cả khi kết nối bị ngắt giữa chừng
struct TransferGuard {
    state: Arc<AppState>,
    transfer_id: Option<String>,
}

impl TransferGuard {
    fn new(state: Arc<AppState>, transfer_id: String) -> Self {
        Self {
            state,
            transfer_id: Some(transfer_id),
        }
    }

    fn finish(mut self) {
        if let Some(id) = self.transfer_id.take() {
            self.state.emit(UiEvent::UploadFinished { transfer_id: id });
        }
    }
}

impl Drop for TransferGuard {
    fn drop(&mut self) {
        if let Some(id) = self.transfer_id.take() {
            self.state.emit(UiEvent::UploadFinished { transfer_id: id });
        }
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(handle_web_root))
        .route("/check-peer", get(handle_check_peer))
        .route("/pair-request", post(handle_pair_request))
        .route("/session-status", get(handle_session_status))
        .route("/events", get(handle_mobile_events))
        .route("/disconnect-session", post(handle_disconnect_session))
        .route("/download-file/:file_id", get(handle_download_file))
        .route(
            "/upload",
            post(handle_upload).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/upload-chunk",
            post(handle_upload_chunk).layer(DefaultBodyLimit::disable()),
        )
        .layer(CorsLayer::permissive())
        .with_state(state)
}

async fn handle_web_root() -> impl IntoResponse {
    (StatusCode::OK, Html(MOBILE_HTML.to_string()))
}

async fn handle_check_peer(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let active = state.active_peer.read().unwrap();
    let body = if let Some(peer) = active.as_ref() {
        Json(serde_json::json!({
            "valid": true,
            "busy": true,
            "active_peer_name": peer.client_name,
            "device_info": peer.device_info
        }))
    } else {
        Json(serde_json::json!({
            "valid": true,
            "busy": false,
            "active_peer_name": null
        }))
    };

    (
        StatusCode::OK,
        [(CACHE_CONTROL, "no-store, no-cache")],
        body,
    )
}

async fn handle_pair_request(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<PairRequestInput>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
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
        if pending.is_some() {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                "Đang có yêu cầu kết nối khác chờ máy tính phê duyệt. Vui lòng thử lại sau ít giây."
                    .to_string(),
            ));
        }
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
    match tokio::time::timeout(Duration::from_secs(60), rx).await {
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
    Query(query): Query<SessionQuery>,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let session_id = query.session_id.as_deref().unwrap_or("");
    let is_connected = state.is_active_session(session_id);

    let body = if !is_connected {
        Json(serde_json::json!({
            "connected": false,
            "message": "Không có kết nối nào đang hoạt động hoặc máy tính đã ngắt kết nối."
        }))
    } else {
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
    };

    ([(CACHE_CONTROL, "no-store, no-cache")], body)
}

enum SseStreamState {
    InitInvalid,
    InitValid {
        state: Arc<AppState>,
        session_id: String,
        rx: broadcast::Receiver<MobileSseEvent>,
    },
    Streaming {
        state: Arc<AppState>,
        session_id: String,
        rx: broadcast::Receiver<MobileSseEvent>,
    },
    Done,
}

/// Luồng Server-Sent Events (SSE) gửi cập nhật tức thì từ máy tính xuống điện thoại (không polling)
async fn handle_mobile_events(
    Query(query): Query<SessionQuery>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let session_id = query.session_id.unwrap_or_default();
    let session_ok = state.is_active_session(&session_id);

    // Đăng ký broadcast receiver TRƯỚC khi đọc danh sách ban đầu để tránh lỡ sự kiện
    let initial_state = if session_ok {
        let rx = state.mobile_tx.subscribe();
        SseStreamState::InitValid {
            state: state.clone(),
            session_id,
            rx,
        }
    } else {
        SseStreamState::InitInvalid
    };

    let event_stream: std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>> =
        Box::pin(stream::unfold(initial_state, |stream_state| async move {
            match stream_state {
                SseStreamState::Done => None,
                SseStreamState::InitInvalid => {
                    let payload = serde_json::json!({
                        "message": "Phiên kết nối không hợp lệ hoặc máy tính đã ngắt kết nối."
                    });
                    let ev = Event::default()
                        .event("disconnected")
                        .data(payload.to_string());
                    Some((Ok(ev), SseStreamState::Done))
                }
                SseStreamState::InitValid {
                    state,
                    session_id,
                    rx,
                } => {
                    let files = state.shared_to_mobile.read().unwrap().clone();
                    let payload = serde_json::json!({ "files": files });
                    let ev = Event::default()
                        .event("shared_files")
                        .data(payload.to_string());
                    Some((
                        Ok(ev),
                        SseStreamState::Streaming {
                            state,
                            session_id,
                            rx,
                        },
                    ))
                }
                SseStreamState::Streaming {
                    state,
                    session_id,
                    mut rx,
                } => loop {
                    if !state.is_active_session(&session_id) {
                        let payload = serde_json::json!({
                            "message": "Máy tính đã ngắt kết nối phiên làm việc này."
                        });
                        let ev = Event::default()
                            .event("disconnected")
                            .data(payload.to_string());
                        return Some((Ok(ev), SseStreamState::Done));
                    }

                    match rx.recv().await {
                        Ok(MobileSseEvent::SharedFiles { files }) => {
                            let payload = serde_json::json!({ "files": files });
                            let ev = Event::default()
                                .event("shared_files")
                                .data(payload.to_string());
                            return Some((
                                Ok(ev),
                                SseStreamState::Streaming {
                                    state,
                                    session_id,
                                    rx,
                                },
                            ));
                        }
                        Ok(MobileSseEvent::Disconnected { message }) => {
                            let payload = serde_json::json!({ "message": message });
                            let ev = Event::default()
                                .event("disconnected")
                                .data(payload.to_string());
                            return Some((Ok(ev), SseStreamState::Done));
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            if !state.is_active_session(&session_id) {
                                let payload = serde_json::json!({
                                    "message": "Máy tính đã ngắt kết nối phiên làm việc này."
                                });
                                let ev = Event::default()
                                    .event("disconnected")
                                    .data(payload.to_string());
                                return Some((Ok(ev), SseStreamState::Done));
                            }
                            let files = state.shared_to_mobile.read().unwrap().clone();
                            let payload = serde_json::json!({ "files": files });
                            let ev = Event::default()
                                .event("shared_files")
                                .data(payload.to_string());
                            return Some((
                                Ok(ev),
                                SseStreamState::Streaming {
                                    state,
                                    session_id,
                                    rx,
                                },
                            ));
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            return None;
                        }
                    }
                },
            }
        }));

    let mut resp = Sse::new(event_stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(10))
                .event(Event::default().event("ping").data("ok")),
        )
        .into_response();

    // Tắt buffering & nén của Cloudflare / Reverse Proxy để SSE đẩy xuống điện thoại tức thì
    let headers = resp.headers_mut();
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store, no-transform"),
    );
    headers.insert(PRAGMA, HeaderValue::from_static("no-cache"));
    headers.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    resp
}

async fn handle_disconnect_session(
    Query(query): Query<SessionQuery>,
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

fn parse_file_sizes(sizes_param: Option<&str>) -> Vec<u64> {
    let Some(raw) = sizes_param else {
        return Vec::new();
    };
    raw.split(',')
        .filter_map(|part| part.trim().parse::<u64>().ok())
        .collect()
}

async fn handle_upload(
    Query(query): Query<UploadQuery>,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let session_id = query.session_id.as_deref().unwrap_or("");
    if !state.is_active_session(session_id) {
        return Err((
            StatusCode::FORBIDDEN,
            "Thiết bị chưa được kết nối hoặc đã bị máy tính ngắt kết nối.".to_string(),
        ));
    }

    let expected_sizes = parse_file_sizes(query.sizes.as_deref());
    let header_content_len = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    let mut saved_files = Vec::new();
    let base_dir = state.save_dir.read().unwrap().clone();
    let daily_dir = base_dir.join(current_date_folder_name());
    tokio::fs::create_dir_all(&daily_dir).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Không thể tạo thư mục lưu theo ngày: {}", e),
        )
    })?;

    let mut field_index: usize = 0;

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

        let expected_size = expected_sizes
            .get(field_index)
            .copied()
            .or_else(|| {
                if field_index == 0 && expected_sizes.is_empty() {
                    header_content_len
                } else {
                    None
                }
            });
        field_index += 1;

        let transfer_id = generate_random_token()[0..10].to_string();
        let guard = TransferGuard::new(state.clone(), transfer_id.clone());

        // Thông báo lên giao diện Desktop ngay khi bắt đầu nhận file
        state.emit(UiEvent::UploadProgress(IncomingTransfer {
            transfer_id: transfer_id.clone(),
            filename: raw_filename.clone(),
            received_bytes: 0,
            total_bytes: expected_size,
            speed_bytes_per_sec: 0.0,
        }));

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
        let transfer_started = Instant::now();
        let mut last_emit = Instant::now();
        let mut window_bytes: u64 = 0;
        let mut smoothed_speed: f64 = 0.0;

        while let Some(chunk) = field.chunk().await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Lỗi nhận chunk dữ liệu: {}", e),
            )
        })? {
            let chunk_len = chunk.len() as u64;
            total_bytes += chunk_len;
            window_bytes += chunk_len;

            out_file.write_all(&chunk).await.map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Lỗi ghi dữ liệu vào ổ cứng: {}", e),
                )
            })?;

            let elapsed = last_emit.elapsed();
            if elapsed >= Duration::from_millis(80) {
                let secs = elapsed.as_secs_f64();
                let inst_speed = if secs > 0.0 {
                    window_bytes as f64 / secs
                } else {
                    0.0
                };
                smoothed_speed = if smoothed_speed == 0.0 {
                    inst_speed
                } else {
                    smoothed_speed * 0.65 + inst_speed * 0.35
                };

                state.emit(UiEvent::UploadProgress(IncomingTransfer {
                    transfer_id: transfer_id.clone(),
                    filename: raw_filename.clone(),
                    received_bytes: total_bytes,
                    total_bytes: expected_size.map(|s| s.max(total_bytes)),
                    speed_bytes_per_sec: smoothed_speed,
                }));

                last_emit = Instant::now();
                window_bytes = 0;
            }
        }

        out_file.flush().await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Lỗi đồng bộ dữ liệu vào ổ cứng: {}", e),
            )
        })?;

        // Phát tiến độ 100% ngắn gọn rồi hoàn tất
        let avg_speed = {
            let secs = transfer_started.elapsed().as_secs_f64();
            if secs > 0.0 {
                total_bytes as f64 / secs
            } else {
                smoothed_speed
            }
        };
        state.emit(UiEvent::UploadProgress(IncomingTransfer {
            transfer_id: transfer_id.clone(),
            filename: raw_filename.clone(),
            received_bytes: total_bytes,
            total_bytes: Some(total_bytes),
            speed_bytes_per_sec: avg_speed,
        }));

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
        guard.finish();
        state.emit(UiEvent::FileReceived(received.clone()));

        saved_files.push(received);
    }

    Ok(Json(serde_json::json!({
        "status": "success",
        "files": saved_files
    })))
}

/// Nhận từng mảnh file (Chunked Upload ~20MB/mảnh) để gửi mượt file dung lượng lớn (vài GB) qua Cloudflare Tunnel
async fn handle_upload_chunk(
    Query(query): Query<ChunkUploadQuery>,
    State(state): State<Arc<AppState>>,
    body: Body,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let session_id = query.session_id.as_deref().unwrap_or("");
    if !state.is_active_session(session_id) {
        return Err((
            StatusCode::FORBIDDEN,
            "Thiết bị chưa được kết nối hoặc đã bị máy tính ngắt kết nối.".to_string(),
        ));
    }

    if query.total_chunks == 0 || query.chunk_index >= query.total_chunks {
        return Err((StatusCode::BAD_REQUEST, "Thông số chunk không hợp lệ.".to_string()));
    }

    // Lấy hoặc khởi tạo phiên upload cho file này
    let (destination_path, transfer_id, raw_filename) = if query.chunk_index == 0 {
        let base_dir = state.save_dir.read().unwrap().clone();
        let daily_dir = base_dir.join(current_date_folder_name());
        tokio::fs::create_dir_all(&daily_dir).await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Không thể tạo thư mục lưu theo ngày: {}", e),
            )
        })?;

        let raw_name = if query.filename.trim().is_empty() {
            "unnamed_file".to_string()
        } else {
            query.filename.clone()
        };
        let final_name = sanitize_filename(&raw_name);
        let dest = daily_dir.join(&final_name);
        let tid = generate_random_token()[0..10].to_string();

        let now = Instant::now();
        {
            let mut map = state.chunked_uploads.lock().unwrap();
            map.insert(
                query.upload_id.clone(),
                ChunkedUploadSession {
                    transfer_id: tid.clone(),
                    raw_filename: raw_name.clone(),
                    final_filename: final_name,
                    destination_path: dest.clone(),
                    received_bytes: 0,
                    total_size: query.total_size,
                    started_at: now,
                    last_emit: now,
                    window_bytes: 0,
                    smoothed_speed: 0.0,
                },
            );
        }

        state.emit(UiEvent::UploadProgress(IncomingTransfer {
            transfer_id: tid.clone(),
            filename: raw_name.clone(),
            received_bytes: 0,
            total_bytes: Some(query.total_size),
            speed_bytes_per_sec: 0.0,
        }));

        (dest, tid, raw_name)
    } else {
        let map = state.chunked_uploads.lock().unwrap();
        let entry = map.get(&query.upload_id).ok_or((
            StatusCode::BAD_REQUEST,
            "Không tìm thấy phiên upload tương ứng (upload_id không tồn tại).".to_string(),
        ))?;
        (
            entry.destination_path.clone(),
            entry.transfer_id.clone(),
            entry.raw_filename.clone(),
        )
    };

    use tokio::io::AsyncWriteExt;
    let mut out_file = if query.chunk_index == 0 {
        tokio::fs::File::create(&destination_path).await
    } else {
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(&destination_path)
            .await
    }
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Không thể mở tệp lưu trữ trên đĩa: {}", e),
        )
    })?;

    let mut data_stream = body.into_data_stream();
    while let Some(chunk_res) = data_stream.next().await {
        let chunk = chunk_res.map_err(|e| {
            // Nếu mất kết nối giữa chừng -> dọn dòng progress
            if let Some(removed) = state.chunked_uploads.lock().unwrap().remove(&query.upload_id) {
                state.emit(UiEvent::UploadFinished {
                    transfer_id: removed.transfer_id,
                });
            }
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Lỗi đọc dữ liệu chunk: {}", e),
            )
        })?;

        let chunk_len = chunk.len() as u64;
        out_file.write_all(&chunk).await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Lỗi ghi chunk vào ổ cứng: {}", e),
            )
        })?;

        let maybe_progress = {
            let mut map = state.chunked_uploads.lock().unwrap();
            if let Some(sess) = map.get_mut(&query.upload_id) {
                sess.received_bytes += chunk_len;
                sess.window_bytes += chunk_len;
                let elapsed = sess.last_emit.elapsed();
                if elapsed >= Duration::from_millis(80) {
                    let secs = elapsed.as_secs_f64();
                    let inst = if secs > 0.0 {
                        sess.window_bytes as f64 / secs
                    } else {
                        0.0
                    };
                    sess.smoothed_speed = if sess.smoothed_speed == 0.0 {
                        inst
                    } else {
                        sess.smoothed_speed * 0.65 + inst * 0.35
                    };
                    sess.last_emit = Instant::now();
                    sess.window_bytes = 0;

                    Some(IncomingTransfer {
                        transfer_id: transfer_id.clone(),
                        filename: raw_filename.clone(),
                        received_bytes: sess.received_bytes,
                        total_bytes: Some(sess.total_size.max(sess.received_bytes)),
                        speed_bytes_per_sec: sess.smoothed_speed,
                    })
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(progress) = maybe_progress {
            state.emit(UiEvent::UploadProgress(progress));
        }
    }

    out_file.flush().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Lỗi đồng bộ chunk xuống ổ cứng: {}", e),
        )
    })?;

    // Nếu là mảnh cuối cùng -> hoàn tất file
    if query.chunk_index + 1 == query.total_chunks {
        let sess = state
            .chunked_uploads
            .lock()
            .unwrap()
            .remove(&query.upload_id);

        if let Some(sess) = sess {
            let secs = sess.started_at.elapsed().as_secs_f64();
            let avg_speed = if secs > 0.0 {
                sess.received_bytes as f64 / secs
            } else {
                sess.smoothed_speed
            };

            state.emit(UiEvent::UploadProgress(IncomingTransfer {
                transfer_id: sess.transfer_id.clone(),
                filename: sess.raw_filename.clone(),
                received_bytes: sess.received_bytes,
                total_bytes: Some(sess.received_bytes),
                speed_bytes_per_sec: avg_speed,
            }));

            let received = ReceivedFile {
                id: generate_random_token()[0..8].to_string(),
                filename: sess.final_filename,
                original_name: sess.raw_filename,
                size_bytes: sess.received_bytes,
                size_formatted: format_size(sess.received_bytes),
                received_at: Local::now().format("%H:%M:%S").to_string(),
                path: sess.destination_path.to_string_lossy().to_string(),
            };

            state.received_files.write().unwrap().push(received.clone());
            state.emit(UiEvent::UploadFinished {
                transfer_id: sess.transfer_id,
            });
            state.emit(UiEvent::FileReceived(received.clone()));

            return Ok(Json(serde_json::json!({
                "status": "completed",
                "file": received
            })));
        }
    }

    Ok(Json(serde_json::json!({
        "status": "chunk_received",
        "chunk_index": query.chunk_index
    })))
}

async fn handle_download_file(
    AxumPath(file_id): AxumPath<String>,
    Query(query): Query<SessionQuery>,
    State(state): State<Arc<AppState>>,
) -> Result<Response, (StatusCode, String)> {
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
        .header(CACHE_CONTROL, "no-store")
        .body(body)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_file_sizes() {
        assert_eq!(parse_file_sizes(None), Vec::<u64>::new());
        assert_eq!(parse_file_sizes(Some("1024,2048,500")), vec![1024, 2048, 500]);
        assert_eq!(parse_file_sizes(Some("100, invalid, 200")), vec![100, 200]);
    }
}
