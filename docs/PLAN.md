# Kế hoạch DeckPanel

## Kiến trúc

```text
phím tắt / nút máy (sau) ──▶ deckpanel-ui (user, chỉ chạy khi mở)
                                   │ D-Bus + polkit
deckpanelctl ──────────────────────┤
                                   ▼
                              deckpaneld (root) ──▶ /sys
```

- `deckpanel-core`: đọc/ghi phần cứng, preset, cấu hình.
- `deckpanel-ipc`: hợp đồng D-Bus (bus `io.github.deckpanel.Daemon1`).
- `deckpaneld`: thường trực, ghi `/sys`, lưu cấu hình ở `/var/lib/deckpanel/config.toml`.
- `deckpanelctl`: dòng lệnh.
- `deckpanel-ui`: bảng nổi (`iced`, vẽ bằng CPU; layer-shell hoặc cửa sổ thường).

## Chức năng bản đầu

- [x] TDP một thanh, mở rộng thành SPL/SPPT/FPPT; mỗi giới hạn clamp riêng.
- [x] Chế độ điện low-power / balanced / performance, áp lại TDP sau khi đổi.
- [x] Preset sẵn, **sửa được** (lưu đè, thêm, xoá): Silent 10W, Performance 15W, Turbo 25W, Custom 18W.
- [x] Giới hạn sạc pin.
- [x] Công suất, nhiệt độ, pin, quạt (đọc 1 giây/lần, chỉ khi bảng mở).
- [x] Cảm ứng, bàn phím, tay cầm. Chặn tay cầm lọt xuống game khi bảng mở.
- [x] Khôi phục preset sau khi khởi động và sau khi ngủ dậy.

## Nút mở bảng

Armoury Crate (bấm ngắn, InputPlumber gọi là `QuickAccess`) mở và đóng bảng. `deckpaneld` để InputPlumber ở `InterceptMode` 1 (tay cầm vẫn vào game, chỉ nút này bị giữ lại và báo qua D-Bus) chừng nào `deckpanel-agent` còn kết nối; `SetInterceptActivation` chỉ root gọi được. Agent là dịch vụ người dùng, không chạy trong chế độ game của Steam.

## Gói việc

| Gói | Phạm vi | Ai làm |
|---|---|---|
| P0 khung, hợp đồng D-Bus | `Cargo.toml`, `deckpanel-ipc` | Claude |
| P1 lõi phần cứng | `crates/deckpanel-core` | DeepSeek |
| P2 dịch vụ nền | `crates/deckpaneld` | DeepSeek |
| P3 dòng lệnh | `crates/deckpanelctl` | DeepSeek |
| P4 giao diện | `crates/deckpanel-ui` | DeepSeek |
| P5 đóng gói, cài đặt | `packaging/` | Claude |
| P6 chạy test, tích hợp, review | toàn repo | Claude + Neon |

## Để sau

- Đường cong quạt, độ sáng, âm lượng, đèn cần analog, tự đổi mức khi cắm sạc.

## Đã thử trên máy thật (19/12/2026)

- Cài bằng `packaging/install.sh`; daemon chạy dưới systemd, ghi được TDP, chế độ điện, giới hạn sạc trong sandbox (ghi lại đúng giá trị đang có).
- `InterceptMode` = 2 khi bảng mở, về 0 khi đóng và khi giao diện bị kill.
- Bảng nổi đè lên game, đọc đủ công suất, nhiệt độ, pin, quạt. Giao diện khoảng 18 MB, daemon khoảng 5 MB, không tốn CPU khi đứng yên.

## Cần thử tiếp

- Bấm D-pad, A, B thật xem InputPlumber có phát `ui_*` như đã đọc trong binary.
- Ngủ rồi dậy: preset đang chọn có được áp lại.
- Đổi chế độ điện có xoá TDP không; `steamos-manager` có ghi đè không.
- Cảm ứng trên màn hình máy; thời gian mở.

## Lưu ý build

`Cargo.lock` ghim `winit-core` 0.31.0-beta.2: bản mới hơn làm `iced_layershell` 0.19.1 không biên dịch. Đừng chạy `cargo update` bừa.
