# opengit

OpenGit là ứng dụng desktop gọn nhẹ viết bằng Rust (eframe/egui) để quản lý nhiều git repo, worktree và nhánh.
Ứng dụng gọi lệnh `git` có sẵn trên máy, không dùng webview.

## Tải về

Xem trang [Releases](https://github.com/caobahuong/opengit/releases). Máy cần cài sẵn `git`.

## Tính năng

- Danh sách repo, danh sách worktree (nhánh, đường dẫn, trạng thái)
- Tạo, xoá (an toàn, không `--force` mặc định), prune worktree
- Chuyển nhánh, chọn giữ lại (stash) hoặc mang theo thay đổi
- Xem diff dạng Unified hoặc Split
- Mở trong editor, mở thư mục, copy đường dẫn (chuột phải vào ô repo / worktree)
- Giao diện sáng, tối hoặc theo hệ thống

## Build từ mã nguồn

```sh
cargo run --release
```

Trên Windows có thể dùng `.\run.ps1` (tự tắt bản đang mở rồi build lại).

Linux cần thêm các gói phát triển GTK3, ví dụ trên Ubuntu:

```sh
sudo apt-get install libgtk-3-dev libxkbcommon-dev libwayland-dev libgl1-mesa-dev
```
