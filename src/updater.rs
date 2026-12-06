use crate::state::{UiEvent, UpdateInfo};
use async_channel::Sender;
use futures_util::StreamExt;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Instant;
use tokio::io::AsyncWriteExt;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/PhanThanh07/ViDrop/releases/latest";

#[derive(Debug, Clone, Deserialize)]
pub struct GithubAsset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Clone)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub update: Option<UpdateInfo>,
}

fn parse_semver(version: &str) -> Option<(u64, u64, u64)> {
    let clean = version.trim().trim_start_matches('v');
    let clean = clean.split('-').next().unwrap_or(clean);
    let parts: Vec<&str> = clean.split('.').collect();
    if parts.len() < 3 {
        return None;
    }
    Some((
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
    ))
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

fn arch_matches(name_lower: &str, arch: &str) -> bool {
    match arch {
        "aarch64" => name_lower.contains("aarch64") || name_lower.contains("arm64"),
        "x86_64" => name_lower.contains("x86_64") || name_lower.contains("x64") || name_lower.contains("amd64"),
        _ => name_lower.contains(arch),
    }
}

fn has_other_arch(name_lower: &str, arch: &str) -> bool {
    match arch {
        "aarch64" => name_lower.contains("x86_64") || name_lower.contains("x64") || name_lower.contains("amd64"),
        "x86_64" => name_lower.contains("aarch64") || name_lower.contains("arm64"),
        _ => false,
    }
}

pub fn select_asset_for_platform<'a>(
    assets: &'a [GithubAsset],
    os: &str,
    arch: &str,
) -> Option<&'a GithubAsset> {
    match os {
        "macos" => {
            // Ưu tiên gói .tar.gz khớp chính xác kiến trúc CPU
            if let Some(a) = assets.iter().find(|a| {
                let n = a.name.to_ascii_lowercase();
                (n.ends_with(".tar.gz") || n.ends_with(".tgz"))
                    && (n.contains("macos") || n.contains("darwin") || n.contains(".app."))
                    && arch_matches(&n, arch)
            }) {
                return Some(a);
            }
            // Dự phòng: gói macOS .tar.gz chung (không gắn nhãn kiến trúc khác)
            assets.iter().find(|a| {
                let n = a.name.to_ascii_lowercase();
                (n.ends_with(".tar.gz") || n.ends_with(".tgz"))
                    && (n.contains("macos") || n.contains("darwin") || n.contains(".app."))
                    && !has_other_arch(&n, arch)
            })
        }
        "windows" => {
            // Ưu tiên file .exe khớp kiến trúc (bỏ qua file setup/installer nếu có bản portable)
            if let Some(a) = assets.iter().find(|a| {
                let n = a.name.to_ascii_lowercase();
                n.ends_with(".exe")
                    && !n.contains("setup")
                    && !n.contains("installer")
                    && arch_matches(&n, arch)
            }) {
                return Some(a);
            }
            assets.iter().find(|a| {
                let n = a.name.to_ascii_lowercase();
                n.ends_with(".exe")
                    && !n.contains("setup")
                    && !n.contains("installer")
                    && !has_other_arch(&n, arch)
            })
        }
        "linux" => assets.iter().find(|a| {
            let n = a.name.to_ascii_lowercase();
            (n.ends_with(".tar.gz") || n.ends_with(".tgz"))
                && n.contains("linux")
                && !has_other_arch(&n, arch)
        }),
        _ => None,
    }
}

fn find_checksum_asset(assets: &[GithubAsset]) -> Option<&GithubAsset> {
    assets.iter().find(|a| {
        let n = a.name.to_ascii_lowercase();
        n == "checksums.sha256" || n == "sha256sums.txt" || n.ends_with(".sha256")
    })
}

pub fn parse_sha256_for_asset(checksums_text: &str, asset_name: &str) -> Option<String> {
    for line in checksums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        let file_basename = Path::new(file)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(file);
        if file == asset_name || file_basename == asset_name {
            if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
                return Some(hash.to_ascii_lowercase());
            }
        }
    }
    None
}

fn build_http_client(timeout_secs: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(format!("ViDrop/{}", CURRENT_VERSION))
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| format!("Không thể khởi tạo kết nối: {}", e))
}

pub async fn check_github_release() -> Result<UpdateCheckResult, String> {
    let client = build_http_client(12)?;

    let resp = client
        .get(GITHUB_LATEST_RELEASE_API)
        .send()
        .await
        .map_err(|e| format!("Không thể kiểm tra cập nhật: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("GitHub API trả về mã lỗi {}", resp.status()));
    }

    let release: GithubRelease = resp
        .json()
        .await
        .map_err(|e| format!("Lỗi đọc thông tin phát hành: {}", e))?;

    let latest_ver = release.tag_name.trim_start_matches('v').to_string();
    let update = if is_newer_version(CURRENT_VERSION, &latest_ver) {
        let matched = select_asset_for_platform(
            &release.assets,
            std::env::consts::OS,
            std::env::consts::ARCH,
        );
        let checksum_url = find_checksum_asset(&release.assets)
            .map(|a| a.browser_download_url.clone());

        Some(UpdateInfo {
            version: latest_ver,
            body: release.body,
            release_url: release.html_url,
            asset_name: matched.map(|a| a.name.clone()),
            asset_url: matched.map(|a| a.browser_download_url.clone()),
            asset_size: matched.map(|a| a.size),
            checksum_url,
        })
    } else {
        None
    };

    Ok(UpdateCheckResult {
        current_version: CURRENT_VERSION.to_string(),
        update,
    })
}

pub async fn download_and_install_update(
    info: UpdateInfo,
    ui_tx: Sender<UiEvent>,
) -> Result<(), String> {
    let asset_url = info
        .asset_url
        .clone()
        .ok_or_else(|| "Bản phát hành này chưa có gói cập nhật OTA tự động cho hệ điều hành của bạn.".to_string())?;
    let asset_name = info
        .asset_name
        .clone()
        .unwrap_or_else(|| "vidrop_update.bin".to_string());

    let _ = ui_tx.try_send(UiEvent::UpdateProgress {
        downloaded: 0,
        total: info.asset_size,
        stage: "Đang kết nối tới GitHub...".to_string(),
    });

    let client = build_http_client(300)?;

    // 1. Nếu release có file checksums.sha256, tải trước để xác thực toàn vẹn
    let expected_sha256 = if let Some(ref csum_url) = info.checksum_url {
        match client.get(csum_url).send().await {
            Ok(resp) if resp.status().is_success() => resp
                .text()
                .await
                .ok()
                .and_then(|txt| parse_sha256_for_asset(&txt, &asset_name)),
            _ => None,
        }
    } else {
        None
    };

    // 2. Tải gói cập nhật theo stream và cập nhật progress bar liên tục
    let resp = client
        .get(&asset_url)
        .send()
        .await
        .map_err(|e| format!("Không thể tải gói cập nhật: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("Máy chủ tải về trả về mã lỗi {}", resp.status()));
    }

    let total_size = resp.content_length().or(info.asset_size);

    let temp_dir = std::env::temp_dir().join(format!(
        "vidrop_ota_{}_{}",
        info.version,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("Không thể tạo thư mục tạm để cập nhật: {}", e))?;

    let download_path = temp_dir.join(&asset_name);
    let mut out_file = tokio::fs::File::create(&download_path)
        .await
        .map_err(|e| format!("Không thể tạo file tạm: {}", e))?;

    let mut stream = resp.bytes_stream();
    let mut downloaded: u64 = 0;
    let mut hasher = Sha256::new();
    let mut last_emit = Instant::now();

    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| format!("Lỗi trong quá trình tải xuống: {}", e))?;
        out_file
            .write_all(&chunk)
            .await
            .map_err(|e| format!("Lỗi ghi dữ liệu cập nhật: {}", e))?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;

        if last_emit.elapsed().as_millis() >= 60 {
            let _ = ui_tx.try_send(UiEvent::UpdateProgress {
                downloaded,
                total: total_size,
                stage: "Ứng dụng sẽ tự động khởi động lại sau khi cài đặt.".to_string(),
            });
            last_emit = Instant::now();
        }
    }

    out_file
        .flush()
        .await
        .map_err(|e| format!("Lỗi lưu file cập nhật: {}", e))?;
    drop(out_file);

    // 3. Xác thực SHA-256 (nếu có)
    if let Some(expected) = expected_sha256 {
        let _ = ui_tx.try_send(UiEvent::UpdateProgress {
            downloaded,
            total: total_size.or(Some(downloaded)),
            stage: "Đang xác thực chữ ký toàn vẹn SHA-256...".to_string(),
        });
        let actual_bytes = hasher.finalize();
        let actual_hex: String = actual_bytes.iter().map(|b| format!("{:02x}", b)).collect();
        if actual_hex != expected {
            let _ = std::fs::remove_dir_all(&temp_dir);
            return Err(
                "Xác thực SHA-256 thất bại! File tải về bị lỗi hoặc không khớp với bản phát hành."
                    .to_string(),
            );
        }
    }

    let _ = ui_tx.try_send(UiEvent::UpdateProgress {
        downloaded: total_size.unwrap_or(downloaded),
        total: total_size.or(Some(downloaded)),
        stage: "Tải xong! Đang cài đặt và khởi động lại ứng dụng...".to_string(),
    });

    // 4. Thay thế ứng dụng hiện tại & khởi động lại (chạy blocking trên thread pool)
    let download_path_clone = download_path.clone();
    let temp_dir_clone = temp_dir.clone();
    let relaunch_target = tokio::task::spawn_blocking(move || {
        install_downloaded_artifact(&download_path_clone, &temp_dir_clone)
    })
    .await
    .map_err(|e| format!("Lỗi tác vụ cài đặt: {}", e))??;

    // Đợi một chút để giao diện hiển thị 100% trước khi restart
    tokio::time::sleep(std::time::Duration::from_millis(350)).await;

    let _ = std::fs::remove_dir_all(&temp_dir);

    relaunch_application(&relaunch_target)?;
    std::process::exit(0);
}

enum RelaunchTarget {
    #[cfg(target_os = "macos")]
    MacAppBundle(PathBuf),
    Executable(PathBuf),
}

fn install_downloaded_artifact(
    download_path: &Path,
    temp_dir: &Path,
) -> Result<RelaunchTarget, String> {
    let current_exe = std::env::current_exe()
        .map_err(|e| format!("Không thể xác định đường dẫn ứng dụng hiện tại: {}", e))?;

    #[cfg(target_os = "macos")]
    {
        let extract_dir = temp_dir.join("extracted");
        std::fs::create_dir_all(&extract_dir)
            .map_err(|e| format!("Không thể tạo thư mục giải nén: {}", e))?;

        let tar_gz = std::fs::File::open(download_path)
            .map_err(|e| format!("Không thể mở gói cập nhật: {}", e))?;
        let decoder = flate2::read::GzDecoder::new(tar_gz);
        let mut archive = tar::Archive::new(decoder);
        archive
            .unpack(&extract_dir)
            .map_err(|e| format!("Lỗi giải nén gói cập nhật: {}", e))?;

        let extracted_app = find_dir_with_extension(&extract_dir, "app");
        let running_app = find_enclosing_mac_app(&current_exe);

        // Trường hợp 1: Đang chạy từ gói `Vi Drop.app` và bản tải về cũng chứa `.app`
        if let (Some(current_app_dir), Some(new_app_dir)) = (running_app, extracted_app.clone()) {
            let new_bin = new_app_dir.join("Contents/MacOS/vidrop");
            if new_bin.exists() {
                set_executable_permissions(&new_bin);
            }

            // Gỡ thuộc tính quarantine của macOS (nếu có)
            let _ = std::process::Command::new("xattr")
                .args(["-cr"])
                .arg(&new_app_dir)
                .status();

            if let Some(parent) = current_app_dir.parent() {
                let backup_app = parent.join(format!(
                    ".ViDrop_backup_{}.app",
                    std::process::id()
                ));
                let _ = std::fs::remove_dir_all(&backup_app);

                if std::fs::rename(&current_app_dir, &backup_app).is_ok() {
                    let move_res = std::fs::rename(&new_app_dir, &current_app_dir)
                        .or_else(|_| copy_dir_recursive(&new_app_dir, &current_app_dir));
                    match move_res {
                        Ok(()) => {
                            let _ = std::fs::remove_dir_all(&backup_app);
                            return Ok(RelaunchTarget::MacAppBundle(current_app_dir));
                        }
                        Err(e) => {
                            // Khôi phục bản cũ nếu lỗi ghi đè
                            let _ = std::fs::rename(&backup_app, &current_app_dir);
                            return Err(format!("Không thể thay thế gói ứng dụng: {}", e));
                        }
                    }
                }
            }
        }

        // Trường hợp 2: Đang chạy trực tiếp từ binary (hoặc không có quyền đổi tên thư mục `.app`)
        let new_bin_path = extracted_app
            .map(|app| app.join("Contents/MacOS/vidrop"))
            .filter(|p| p.exists())
            .or_else(|| find_binary_named(&extract_dir, "vidrop"))
            .ok_or_else(|| "Không tìm thấy tệp thực thi 'vidrop' trong gói cập nhật.".to_string())?;

        set_executable_permissions(&new_bin_path);
        self_replace::self_replace(&new_bin_path)
            .map_err(|e| format!("Không thể tự thay thế tệp thực thi: {}", e))?;

        if let Some(app_bundle) = find_enclosing_mac_app(&current_exe) {
            return Ok(RelaunchTarget::MacAppBundle(app_bundle));
        }
        return Ok(RelaunchTarget::Executable(current_exe));
    }

    #[cfg(target_os = "windows")]
    {
        let _ = temp_dir;
        self_replace::self_replace(download_path)
            .map_err(|e| format!("Không thể tự thay thế tệp .exe: {}", e))?;
        return Ok(RelaunchTarget::Executable(current_exe));
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let extract_dir = temp_dir.join("extracted");
        std::fs::create_dir_all(&extract_dir)
            .map_err(|e| format!("Không thể tạo thư mục giải nén: {}", e))?;
        let tar_gz = std::fs::File::open(download_path)
            .map_err(|e| format!("Không thể mở gói cập nhật: {}", e))?;
        let decoder = flate2::read::GzDecoder::new(tar_gz);
        let mut archive = tar::Archive::new(decoder);
        archive
            .unpack(&extract_dir)
            .map_err(|e| format!("Lỗi giải nén gói cập nhật: {}", e))?;

        let new_bin_path = find_binary_named(&extract_dir, "vidrop")
            .ok_or_else(|| "Không tìm thấy tệp thực thi 'vidrop' trong gói cập nhật.".to_string())?;
        set_executable_permissions(&new_bin_path);
        self_replace::self_replace(&new_bin_path)
            .map_err(|e| format!("Không thể tự thay thế tệp thực thi: {}", e))?;
        Ok(RelaunchTarget::Executable(current_exe))
    }
}

fn relaunch_application(target: &RelaunchTarget) -> Result<(), String> {
    match target {
        #[cfg(target_os = "macos")]
        RelaunchTarget::MacAppBundle(app_path) => {
            std::process::Command::new("sh")
                .arg("-c")
                .arg("sleep 0.6 && open -n \"$1\"")
                .arg("_")
                .arg(app_path)
                .spawn()
                .map_err(|e| format!("Không thể khởi động lại ứng dụng: {}", e))?;
            Ok(())
        }
        RelaunchTarget::Executable(exe_path) => {
            #[cfg(unix)]
            {
                std::process::Command::new("sh")
                    .arg("-c")
                    .arg("sleep 0.6 && \"$1\" >/dev/null 2>&1 &")
                    .arg("_")
                    .arg(exe_path)
                    .spawn()
                    .map_err(|e| format!("Không thể khởi động lại ứng dụng: {}", e))?;
            }
            #[cfg(windows)]
            {
                std::process::Command::new(exe_path)
                    .spawn()
                    .map_err(|e| format!("Không thể khởi động lại ứng dụng: {}", e))?;
            }
            Ok(())
        }
    }
}

#[cfg(unix)]
fn set_executable_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        perms.set_mode(0o755);
        let _ = std::fs::set_permissions(path, perms);
    }
}

#[cfg(target_os = "macos")]
fn find_enclosing_mac_app(exe_path: &Path) -> Option<PathBuf> {
    for ancestor in exe_path.ancestors() {
        if ancestor.extension().and_then(|e| e.to_str()) == Some("app") {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn find_dir_with_extension(root: &Path, ext: &str) -> Option<PathBuf> {
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if p.extension().and_then(|e| e.to_str()) == Some(ext) {
                    return Some(p);
                }
                if let Some(found) = find_dir_with_extension(&p, ext) {
                    return Some(found);
                }
            }
        }
    }
    None
}

#[cfg(unix)]
fn find_binary_named(root: &Path, name: &str) -> Option<PathBuf> {
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() && p.file_name().and_then(|n| n.to_str()) == Some(name) {
                return Some(p);
            }
            if p.is_dir() {
                if let Some(found) = find_binary_named(&p, name) {
                    return Some(found);
                }
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else {
            std::fs::copy(entry.path(), &dst_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_newer_version() {
        assert!(is_newer_version("1.0.6", "1.0.7"));
        assert!(is_newer_version("1.0.6", "v1.1.0"));
        assert!(is_newer_version("1.0.6", "2.0.0"));
        assert!(!is_newer_version("1.0.6", "1.0.6"));
        assert!(!is_newer_version("1.0.6", "1.0.5"));
    }

    #[test]
    fn test_parse_sha256_for_asset() {
        let hash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let content = format!(
            "{}  ViDrop-v1.0.7-macOS-aarch64.tar.gz\n{} *dist/ViDrop-v1.0.7-Windows-x86_64.exe\n",
            hash, hash
        );
        assert_eq!(
            parse_sha256_for_asset(&content, "ViDrop-v1.0.7-macOS-aarch64.tar.gz"),
            Some(hash.to_string())
        );
        assert_eq!(
            parse_sha256_for_asset(&content, "ViDrop-v1.0.7-Windows-x86_64.exe"),
            Some(hash.to_string())
        );
        assert_eq!(parse_sha256_for_asset(&content, "missing.exe"), None);
    }

    #[test]
    fn test_select_asset_for_platform() {
        let assets = vec![
            GithubAsset {
                name: "ViDrop-v1.0.7-macOS-aarch64.dmg".into(),
                browser_download_url: "https://example.com/mac.dmg".into(),
                size: 100,
            },
            GithubAsset {
                name: "ViDrop-v1.0.7-macOS-aarch64.tar.gz".into(),
                browser_download_url: "https://example.com/mac.tar.gz".into(),
                size: 90,
            },
            GithubAsset {
                name: "ViDrop-v1.0.7-Windows-x86_64.exe".into(),
                browser_download_url: "https://example.com/win.exe".into(),
                size: 80,
            },
        ];

        assert_eq!(
            select_asset_for_platform(&assets, "macos", "aarch64").map(|a| a.name.as_str()),
            Some("ViDrop-v1.0.7-macOS-aarch64.tar.gz")
        );
        assert_eq!(
            select_asset_for_platform(&assets, "windows", "x86_64").map(|a| a.name.as_str()),
            Some("ViDrop-v1.0.7-Windows-x86_64.exe")
        );
    }
}
