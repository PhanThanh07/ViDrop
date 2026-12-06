# Vi Drop Desktop (GPUI Native)

Ứng dụng desktop truyền & nhận file 2 chiều an toàn giữa điện thoại (iOS & Android) và máy tính qua mạng Wi-Fi nội bộ bằng mã QR, viết hoàn toàn bằng **Rust + GPUI (GPU-accelerated native UI)** và **Axum**.

## 🚀 Tính năng nổi bật

1. **Giao diện Native siêu nhẹ (GPUI):**
   - Render trực tiếp bằng GPU (Metal trên macOS, DirectX trên Windows), không sử dụng WebView hay Node.js, tiết kiệm RAM tối đa và khởi động tức thì.
   - Hỗ trợ **Giao diện sáng (Light)** và **Giao diện tối (Dark)** với nút chuyển đổi 1-click và tự động lưu cấu hình.
   - Render mã QR trực tiếp bằng GPU sắc nét ở mọi độ phân giải Retina/HiDPI.
2. **Kết nối độc lập & Phê duyệt chủ động:**
   - Chỉ cho phép **1 điện thoại kết nối tại một thời điểm**; khi quét QR, người dùng điện thoại nhập tên và máy tính hiện hộp thoại xác nhận cho phép/từ chối.
   - Nút **Ngắt kết nối** ngay trên thanh tiêu đề giúp đóng phiên và làm sạch toàn bộ trạng thái gửi/nhận trên cả 2 thiết bị.
3. **Truyền & Nhận file 2 chiều tốc độ cao:**
   - **Máy tính → Điện thoại:** Kéo & thả file hoặc cả thư mục trực tiếp vào ứng dụng (hoặc bấm **Chọn file gửi**), điện thoại có thể tải ngay qua Wi-Fi.
   - **Điện thoại → Máy tính:** Stream multipart trực tiếp xuống ổ cứng từng chunk (không nạp toàn bộ file vào RAM), lưu gọn vào thư mục con theo ngày (`DD-MM-YYYY`), hỗ trợ mở nhanh, định vị trong Finder/Explorer, đổi thư mục lưu.
4. **Cập nhật phiên bản:**
   - Tự động kiểm tra bản phát hành mới nhất trên GitHub Releases và hỗ trợ kiểm tra thủ công bằng nút **Cập nhật**.

---

## 🛠 Hướng dẫn phát triển & Chạy ứng dụng

### 1. Chạy ở chế độ Development
```bash
cargo run
```

### 2. Chạy Unit Tests
```bash
cargo test
```

### 3. Biên dịch bản Release tối ưu
```bash
cargo build --release
```
File thực thi sau khi build nằm tại:
- macOS / Linux: `target/release/vidrop`
- Windows: `target/release/vidrop.exe`
