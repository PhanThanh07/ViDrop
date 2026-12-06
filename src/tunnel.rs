use crate::state::{AppState, UiEvent, percent_encode};
use futures_util::StreamExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;

struct RunningTunnel {
    stop_tx: Option<oneshot::Sender<()>>,
    pid: Option<u32>,
}

pub struct TunnelManager {
    running: Arc<Mutex<Option<RunningTunnel>>>,
}

impl TunnelManager {
    pub fn new() -> Self {
        Self {
            running: Arc::new(Mutex::new(None)),
        }
    }

    pub fn start(&self, state: Arc<AppState>, tokio_handle: &tokio::runtime::Handle) {
        // Dừng tunnel cũ nếu đang tồn tại
        self.stop_inner(Some(&state), None);

        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        {
            let mut guard = self.running.lock().unwrap();
            *guard = Some(RunningTunnel {
                stop_tx: Some(stop_tx),
                pid: None,
            });
        }

        let running_ref = self.running.clone();
        let port = state.port;

        tokio_handle.spawn(async move {
            run_tunnel_lifecycle(state, running_ref, port, stop_rx).await;
        });
    }

    pub fn stop(&self, state: &AppState) {
        self.stop_inner(Some(state), None);
    }

    fn stop_inner(&self, state: Option<&AppState>, error: Option<String>) {
        let taken = {
            let mut guard = self.running.lock().unwrap();
            guard.take()
        };

        if let Some(mut rt) = taken {
            if let Some(tx) = rt.stop_tx.take() {
                let _ = tx.send(());
            }
            if let Some(pid) = rt.pid {
                kill_pid(pid);
            }
        }

        if let Some(st) = state {
            if let Ok(info) = st.set_tunnel_url(None, None) {
                st.emit(UiEvent::TunnelStopped { info, error });
            }
        }
    }
}

impl Drop for TunnelManager {
    fn drop(&mut self) {
        self.stop_inner(None, None);
    }
}

async fn run_tunnel_lifecycle(
    state: Arc<AppState>,
    running_ref: Arc<Mutex<Option<RunningTunnel>>>,
    port: u16,
    mut stop_rx: oneshot::Receiver<()>,
) {
    // 1. Tìm hoặc tự động tải binary `cloudflared`
    let bin_path = match ensure_cloudflared(&state).await {
        Ok(p) => p,
        Err(err) => {
            clear_running(&running_ref);
            if let Ok(info) = state.set_tunnel_url(None, None) {
                state.emit(UiEvent::TunnelStopped {
                    info,
                    error: Some(err),
                });
            }
            return;
        }
    };

    // Nếu người dùng đã bấm tắt trong lúc tải cloudflared -> thoát ngay
    if stop_rx.try_recv().is_ok() {
        clear_running(&running_ref);
        return;
    }

    state.emit(UiEvent::TunnelStatus(
        "🌐 Đang mở đường hầm Cloudflare HTTPS...".to_string(),
    ));

    // 2. Khởi chạy `cloudflared tunnel --url http://127.0.0.1:<port> --no-autoupdate`
    let mut cmd = tokio::process::Command::new(&bin_path);
    cmd.args([
        "tunnel",
        "--url",
        &format!("http://127.0.0.1:{}", port),
        "--no-autoupdate",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);

    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            clear_running(&running_ref);
            if let Ok(info) = state.set_tunnel_url(None, None) {
                state.emit(UiEvent::TunnelStopped {
                    info,
                    error: Some(format!("Không thể khởi chạy cloudflared: {}", e)),
                });
            }
            return;
        }
    };

    // Ghi nhận PID để có thể tắt ngay lập tức khi đóng app
    let should_abort = {
        let mut guard = running_ref.lock().unwrap();
        if let Some(ref mut rt) = *guard {
            rt.pid = child.id();
            false
        } else {
            true
        }
    };
    if should_abort {
        let _ = child.kill().await;
        return;
    }

    // 3. Đọc stderr + stdout tìm URL `https://*.trycloudflare.com`
    let (url_tx, mut url_rx) = tokio::sync::mpsc::channel::<String>(4);

    if let Some(stderr) = child.stderr.take() {
        let tx = url_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(url) = extract_trycloudflare_url(&line) {
                    let _ = tx.send(url).await;
                }
            }
        });
    }
    if let Some(stdout) = child.stdout.take() {
        let tx = url_tx;
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(url) = extract_trycloudflare_url(&line) {
                    let _ = tx.send(url).await;
                }
            }
        });
    }

    // Chờ URL trong tối đa 25 giây
    let found_url = tokio::select! {
        _ = &mut stop_rx => {
            let _ = child.kill().await;
            clear_running(&running_ref);
            return;
        }
        res = tokio::time::timeout(Duration::from_secs(25), url_rx.recv()) => {
            match res {
                Ok(Some(url)) => Some(url),
                _ => None,
            }
        }
    };

    let Some(public_url) = found_url else {
        let _ = child.kill().await;
        clear_running(&running_ref);
        if let Ok(info) = state.set_tunnel_url(None, None) {
            state.emit(UiEvent::TunnelStopped {
                info,
                error: Some(
                    "Không thể tạo đường hầm Internet Cloudflare (quá thời gian chờ). Vui lòng kiểm tra kết nối mạng."
                        .to_string(),
                ),
            });
        }
        return;
    };

    // Rút gọn link tự động (ưu tiên is.gd, dự phòng tinyurl.com) để người dùng gõ tay cực nhanh
    state.emit(UiEvent::TunnelStatus(
        "🔗 Đang tạo link rút gọn dễ nhập...".to_string(),
    ));
    let short_url = shorten_url(&public_url).await;

    // Cập nhật trạng thái và mã QR sang chế độ Internet HTTPS!
    match state.set_tunnel_url(Some(public_url), short_url) {
        Ok(info) => {
            state.emit(UiEvent::TunnelReady(info));
        }
        Err(err) => {
            let _ = child.kill().await;
            clear_running(&running_ref);
            if let Ok(info) = state.set_tunnel_url(None, None) {
                state.emit(UiEvent::TunnelStopped {
                    info,
                    error: Some(err),
                });
            }
            return;
        }
    }

    // 4. Giữ tiến trình cloudflared sống cho đến khi người dùng bấm tắt hoặc tiến trình dừng bất ngờ
    tokio::select! {
        _ = &mut stop_rx => {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        status = child.wait() => {
            let still_expected = {
                let mut guard = running_ref.lock().unwrap();
                guard.take().is_some()
            };
            if still_expected {
                let reason = match status {
                    Ok(s) => format!("Đường hầm Internet đã tự ngắt ({}). Đã chuyển về mạng LAN.", s),
                    Err(e) => format!("Lỗi đường hầm Internet: {}. Đã chuyển về mạng LAN.", e),
                };
                if let Ok(info) = state.set_tunnel_url(None, None) {
                    state.emit(UiEvent::TunnelStopped {
                        info,
                        error: Some(reason),
                    });
                }
            }
        }
    }
}

/// Rút gọn URL tự động qua `spoo.me` (hỗ trợ `*.trycloudflare.com`, redirect HTTPS 302 trực tiếp không quảng cáo).
/// Nếu dịch vụ lỗi, trả về `None` để dùng trực tiếp link Cloudflare.
async fn shorten_url(long_url: &str) -> Option<String> {
    let client = reqwest::Client::builder()
        .user_agent("ViDrop/2.2")
        .timeout(Duration::from_secs(8))
        .build()
        .ok()?;

    let form_body = format!("url={}", percent_encode(long_url));
    if let Ok(resp) = client
        .post("https://spoo.me/")
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form_body)
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(json) = resp.json::<serde_json::Value>().await {
                if let Some(raw_short) = json.get("short_url").and_then(|v| v.as_str()) {
                    if let Some(clean) = normalize_spoo_me_url(raw_short) {
                        return Some(clean);
                    }
                }
            }
        }
    }

    None
}

pub fn normalize_spoo_me_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let https_url = if let Some(rest) = trimmed.strip_prefix("http://spoo.me/") {
        format!("https://spoo.me/{}", rest)
    } else {
        trimmed.to_string()
    };
    let prefix = "https://spoo.me/";
    if https_url.starts_with(prefix)
        && https_url.len() > prefix.len()
        && !https_url.chars().any(char::is_whitespace)
    {
        Some(https_url)
    } else {
        None
    }
}

fn clear_running(running_ref: &Arc<Mutex<Option<RunningTunnel>>>) {
    let mut guard = running_ref.lock().unwrap();
    *guard = None;
}

fn managed_cloudflared_path() -> PathBuf {
    let base = dirs::data_local_dir()
        .or_else(dirs::config_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("ViDrop")
        .join("bin");

    #[cfg(target_os = "windows")]
    {
        base.join("cloudflared.exe")
    }
    #[cfg(not(target_os = "windows"))]
    {
        base.join("cloudflared")
    }
}

fn find_existing_cloudflared() -> Option<PathBuf> {
    let managed = managed_cloudflared_path();
    if managed.is_file() {
        return Some(managed);
    }

    // Kiểm tra các vị trí cài đặt phổ biến trên macOS/Linux
    #[cfg(not(target_os = "windows"))]
    {
        for candidate in [
            "/opt/homebrew/bin/cloudflared",
            "/usr/local/bin/cloudflared",
            "/usr/bin/cloudflared",
        ] {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    // Kiểm tra trong biến môi trường PATH
    let exe_name = if cfg!(target_os = "windows") {
        "cloudflared.exe"
    } else {
        "cloudflared"
    };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let full = dir.join(exe_name);
            if full.is_file() {
                return Some(full);
            }
        }
    }

    None
}

fn cloudflared_download_spec() -> Result<(&'static str, bool), String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok((
            "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-darwin-arm64.tgz",
            true,
        )),
        ("macos", "x86_64") => Ok((
            "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-darwin-amd64.tgz",
            true,
        )),
        ("windows", _) => Ok((
            "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-amd64.exe",
            false,
        )),
        ("linux", "aarch64") => Ok((
            "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-arm64",
            false,
        )),
        ("linux", "x86_64") => Ok((
            "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-amd64",
            false,
        )),
        (os, arch) => Err(format!(
            "Hệ điều hành {}/{} chưa hỗ trợ tự tải cloudflared. Vui lòng cài đặt cloudflared thủ công vào PATH.",
            os, arch
        )),
    }
}

async fn ensure_cloudflared(state: &AppState) -> Result<PathBuf, String> {
    if let Some(existing) = find_existing_cloudflared() {
        return Ok(existing);
    }

    let (download_url, is_tgz) = cloudflared_download_spec()?;
    let target_path = managed_cloudflared_path();

    if let Some(parent) = target_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Không thể tạo thư mục lưu cloudflared: {}", e))?;
    }

    state.emit(UiEvent::TunnelStatus(
        "⬇️ Đang tải cloudflared cho lần đầu sử dụng...".to_string(),
    ));

    let client = reqwest::Client::builder()
        .user_agent("ViDrop-Tunnel/2.1")
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|e| format!("Lỗi khởi tạo HTTP client: {}", e))?;

    let resp = client
        .get(download_url)
        .send()
        .await
        .map_err(|e| format!("Không thể tải cloudflared từ GitHub: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!(
            "Tải cloudflared thất bại (HTTP {})",
            resp.status()
        ));
    }

    let total_size = resp.content_length();
    let temp_download = target_path.with_extension(if is_tgz { "tgz.tmp" } else { "tmp" });
    let mut out = tokio::fs::File::create(&temp_download)
        .await
        .map_err(|e| format!("Không thể tạo tệp tạm cloudflared: {}", e))?;

    let mut stream = resp.bytes_stream();
    let mut downloaded: u64 = 0;
    let mut last_emit = std::time::Instant::now();

    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| format!("Lỗi tải cloudflared: {}", e))?;
        out.write_all(&chunk)
            .await
            .map_err(|e| format!("Lỗi ghi cloudflared: {}", e))?;
        downloaded += chunk.len() as u64;

        if last_emit.elapsed().as_millis() >= 250 {
            let msg = if let Some(total) = total_size {
                let pct = ((downloaded as f64 / total as f64) * 100.0).min(100.0).round() as u32;
                format!("⬇️ Đang tải cloudflared ({}%)...", pct)
            } else {
                format!(
                    "⬇️ Đang tải cloudflared ({:.1} MB)...",
                    downloaded as f64 / (1024.0 * 1024.0)
                )
            };
            state.emit(UiEvent::TunnelStatus(msg));
            last_emit = std::time::Instant::now();
        }
    }
    out.flush()
        .await
        .map_err(|e| format!("Lỗi đồng bộ tệp cloudflared: {}", e))?;
    drop(out);

    if is_tgz {
        state.emit(UiEvent::TunnelStatus(
            "📦 Đang giải nén cloudflared...".to_string(),
        ));
        let tgz_path = temp_download.clone();
        let dst_path = target_path.clone();
        tokio::task::spawn_blocking(move || extract_cloudflared_tgz(&tgz_path, &dst_path))
            .await
            .map_err(|e| format!("Lỗi tác vụ giải nén: {}", e))??;
        let _ = std::fs::remove_file(&temp_download);
    } else {
        std::fs::rename(&temp_download, &target_path)
            .map_err(|e| format!("Không thể lưu binary cloudflared: {}", e))?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(&target_path) {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            let _ = std::fs::set_permissions(&target_path, perms);
        }
    }

    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("xattr")
            .args(["-cr"])
            .arg(&target_path)
            .status();
    }

    Ok(target_path)
}

fn extract_cloudflared_tgz(tgz_path: &Path, dst_path: &Path) -> Result<(), String> {
    let file =
        std::fs::File::open(tgz_path).map_err(|e| format!("Không thể mở file .tgz: {}", e))?;
    let decoder = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);

    let entries = archive
        .entries()
        .map_err(|e| format!("Lỗi đọc nội dung .tgz: {}", e))?;

    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("Lỗi đọc mục .tgz: {}", e))?;
        if let Ok(path) = entry.path() {
            if path.file_name().and_then(|n| n.to_str()) == Some("cloudflared") {
                entry
                    .unpack(dst_path)
                    .map_err(|e| format!("Lỗi giải nén cloudflared: {}", e))?;
                return Ok(());
            }
        }
    }

    Err("Không tìm thấy tệp thực thi 'cloudflared' trong gói tải về.".to_string())
}

pub fn extract_trycloudflare_url(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let rest = &line[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '|' || c == '"' || c == '\'' || c == ')')
        .unwrap_or(rest.len());
    let candidate = rest[..end].trim_end_matches('/');
    if candidate.ends_with(".trycloudflare.com") && candidate.len() > "https://.trycloudflare.com".len() {
        Some(candidate.to_string())
    } else {
        None
    }
}

fn kill_pid(pid: u32) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_trycloudflare_url() {
        let line = "2026-12-06T03:00:00Z INF |  https://gentle-breeze-1234.trycloudflare.com  |";
        assert_eq!(
            extract_trycloudflare_url(line),
            Some("https://gentle-breeze-1234.trycloudflare.com".to_string())
        );

        let no_match = "2026-12-06T03:00:00Z INF Visit https://cloudflare.com for docs";
        assert_eq!(extract_trycloudflare_url(no_match), None);
    }

    #[test]
    fn test_normalize_spoo_me_url() {
        assert_eq!(
            normalize_spoo_me_url("  http://spoo.me/ThbnOL\n"),
            Some("https://spoo.me/ThbnOL".to_string())
        );
        assert_eq!(
            normalize_spoo_me_url("https://spoo.me/Ab12Cd"),
            Some("https://spoo.me/Ab12Cd".to_string())
        );
        assert_eq!(normalize_spoo_me_url("Error: invalid"), None);
    }
}
