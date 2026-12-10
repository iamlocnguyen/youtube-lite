# YouTube Lite (`ytb-lite`)

Ứng dụng desktop **YouTube Lite** viết bằng **Rust** cho Windows — không quảng cáo kiểu Brave, hỗ trợ đăng nhập tài khoản Google đầy đủ, và tối ưu RAM siêu nhẹ.

## Tính năng chính
- **Chặn quảng cáo 2 lớp kiểu Brave:**
  - Tầng mạng: nhúng thẳng engine Rust [`adblock`](https://crates.io/crates/adblock) của Brave vào WebView2 COM (`WebResourceRequested`) để chặn request quảng cáo & tracking trước khi ra mạng.
  - Tầng ứng dụng: lọc bỏ trường quảng cáo (`adPlacements`, `playerAds`, `adSlots`) trong phản hồi YouTube, ẩn khung quảng cáo & tắt Ambient Mode nặng GPU/RAM.
- **Đăng nhập Google 100% chuẩn:** Dùng nhân WebView2 thật và lưu phiên cục bộ tại `%LOCALAPPDATA%\ytb-lite\webview2`, whitelist cứng các domain xác thực Google.
- **Tối ưu RAM cực nhẹ:**
  - File thực thi chỉ **~2.5 MB**.
  - Tổng RAM Working Set (cả cây tiến trình WebView2) ~**38 MB** khi duyệt ở chế độ Lite (`m.youtube.com`), nhờ `--disable-gpu`, giới hạn V8 heap, `ICoreWebView2_19::SetMemoryUsageTargetLevel(LOW)` và dọn working set định kỳ.

## Cài đặt 1-click (Windows 10/11)
Chỉ cần tải repo về và **bấm đúp vào [`install.bat`](install.bat)**:
1. Tự kiểm tra **WebView2 Runtime** (cài qua `winget` nếu máy thiếu).
2. Tự tạo thư mục môi trường riêng **`.env/`** ngay trong thư mục dự án (`RUSTUP_HOME` & `CARGO_HOME`) và cài toolchain Rust GNU (`stable-x86_64-pc-windows-gnu`) — **không sửa PATH toàn máy, không cần cài Visual Studio / MSVC Build Tools**.
3. Tự biên dịch bản `release` tối ưu bằng chính môi trường trong `.env/`.
4. Cài đặt vào `%LOCALAPPDATA%\ytb-lite\app\` và tự tạo shortcut **YouTube Lite** kèm icon YouTube ngoài **Desktop**.

Để gỡ cài đặt, bấm đúp vào [`uninstall.bat`](uninstall.bat).

## Phím tắt trong ứng dụng
| Phím tắt | Chức năng |
| :--- | :--- |
| `Ctrl + Shift + M` | Chuyển đổi qua lại giữa chế độ **Lite** (`m.youtube.com`) và **Desktop** (`www.youtube.com`) |
| `Ctrl + Shift + A` | Bật / tắt khiên chặn quảng cáo (hiển thị bộ đếm trên thanh tiêu đề) |
| `Alt + Left` / `Alt + Right` | Quay lại / Đi tiếp |
| `F5` | Tải lại trang |
