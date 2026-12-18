# DeckPanel

Bảng chỉnh nhanh kiểu Armoury Crate cho ROG Ally trên Linux, viết bằng Rust.

Kế hoạch chi tiết và tiến độ: [docs/PLAN.md](docs/PLAN.md).

## Thành phần

- `deckpanel-core`: đọc và kiểm tra giới hạn phần cứng.
- `deckpaneld`: dịch vụ nền chạy quyền root (chưa làm).
- `deckpanelctl`: lệnh dòng lệnh. Hiện có `status`.
- Giao diện nổi (`iced` + `iced_layershell`): chưa làm.

## Thứ tự làm

1. Dịch vụ nền và lệnh: TDP, chế độ điện, giới hạn sạc.
2. Bắt tín hiệu nút bấm.
3. Bảng nổi.
4. Đường cong quạt.

## Chạy thử

```bash
cargo test
cargo run -p deckpanelctl -- status
```
