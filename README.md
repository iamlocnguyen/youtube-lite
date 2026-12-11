# YouTube Lite

Ứng dụng desktop **YouTube Lite** viết bằng **Native Rust (`eframe`/`egui`)** cho Windows x64 — giao diện ngoài nhẹ, không chạy WebView2 nền (~87 MB Private RAM), bên trong kết nối thẳng YouTube thật của Google (InnerTube API + đăng nhập Google mã hóa Windows DPAPI + phát video `mpv` giải mã phần cứng GPU không quảng cáo).

## Tính năng chính
- **100% Native Rust UI (`ytb-lite.exe`):** Không nạp WebView2 ở tiến trình chính (`0` tiến trình `msedgewebview2.exe` chạy nền), hỗ trợ tiếng Việt đầy đủ, cache thumbnail giới hạn RAM.
- **Đăng nhập Google an toàn & cô lập (`ytb-login.exe`):** Chỉ bật cửa sổ đăng nhập WebView2 đúng 1 lần khi bạn bấm **Đăng nhập Google**, trích xuất cookie mã hóa bằng **Windows DPAPI** (`%LOCALAPPDATA%\ytb-lite\auth.dpapi`), rồi tự đóng sạch WebView2.
- **Dữ liệu YouTube thật:** Trang chủ cá nhân hóa (Home), Kênh đăng ký (Subscriptions), Tìm kiếm (Search), phân trang "Tải thêm".
- **Phát video mượt, không quảng cáo (`mpv` + `yt-dlp`):** Giải mã GPU cứng (`--hwdec=auto-safe`), chọn chất lượng (`480p` / `720p` / `1080p` / `1440p` / `Best`), phụ đề tự động (`vi,en`), điều khiển Play/Pause/Seek/Volume ngay trên ứng dụng qua Windows Named Pipe IPC.

## Cài đặt 1-click
Chạy file `install.bat` (nhấp đúp):
- Tự cài môi trường Rust GNU cục bộ vào `.env\` (không đụng `PATH`, không cần Visual Studio/MSVC).
- Biên dịch `ytb-lite.exe` + `ytb-login.exe` bản release.
- Tự tải sẵn `mpv.exe` và `yt-dlp.exe` bản portable vào `%LOCALAPPDATA%\ytb-lite\bin\`.
- Tạo shortcut **YouTube Lite** ngoài Desktop.

## Gỡ cài đặt
Chạy `uninstall.bat` để gỡ ứng dụng, shortcut Desktop và tùy chọn xóa phiên đăng nhập Google.
