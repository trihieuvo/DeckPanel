# DeckPanel

Bảng chỉnh nhanh kiểu Armoury Crate cho ROG Ally trên Linux, viết bằng Rust.

Kế hoạch chi tiết và tiến độ: [docs/PLAN.md](docs/PLAN.md).
Thiết kế 7 tính năng: [docs/THIET-KE-7-TINH-NANG.md](docs/THIET-KE-7-TINH-NANG.md).

## Thành phần

- `deckpanel-core`: đọc và kiểm tra giới hạn phần cứng, đường cong quạt, CPU boost, GPU, đèn RGB, tuỳ chọn firmware.
- `deckpaneld`: dịch vụ nền chạy quyền root, ghi `/sys`, lưu cấu hình ở `/var/lib/deckpanel/config.toml`, chuyển chế độ InputPlumber.
- `deckpanelctl`: lệnh dòng lệnh (`status`, `doctor`, TDP, quạt, RGB, firmware, chế độ tay cầm, preset, ...).
- `deckpanel-agent`: dịch vụ người dùng, mở bảng bằng nút Armoury Crate và báo pin yếu.
- `deckpanel-ui`: bảng nổi (`iced` + `iced_layershell`), xoay màn hình máy và bật/tắt MangoHud bằng quyền người dùng.

Đường cong quạt do DeckPanel ghi (Tự động của firmware không bị đụng tới) luôn giữ
tối thiểu 10% ở mọi nhiệt độ; nhiệt độ cao vẫn có sàn an toàn cao hơn.

## Chạy thử

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p deckpanelctl -- status
cargo run -p deckpanelctl -- doctor
cargo run -p deckpanelctl -- rgb
cargo run -p deckpanelctl -- firmware
cargo run -p deckpanelctl -- input-mode
```

`deckpanelctl doctor` chỉ đọc, không cần sudo và không ghi gì: kiểm tra daemon/D-Bus,
agent, InputPlumber `CompositeDevice0`/`InterceptMode`, polkit, các điều khiển sysfs
(kể cả LED RGB và firmware-attributes), `wpctl`/`pactl`/`kscreen-doctor`,
power-profiles-daemon, steamos-manager và bản cài trùng.
Mỗi mục in một dòng `OK` / `WARN` / `ERROR` kèm cách sửa; mã thoát khác 0 chỉ khi có `ERROR`.

Giao diện `deckpanel-ui` mặc định dùng tiếng Anh (không tự theo locale hệ thống);
chọn ngôn ngữ bằng `--lang en|vi` hoặc biến môi trường `DECKPANEL_LANG`
(`--lang` ưu tiên hơn `DECKPANEL_LANG`).

## Đèn RGB, tuỳ chọn firmware, xoay màn hình, chuột + phím, MangoHud

- **Đèn RGB** quanh cần analog: daemon gửi gói thẳng tới `hidraw` của tay cầm
  (`0b05:1abe`, report `0x5A`), vì LED của kernel cắt màu về 255 và không làm đèn
  sáng. Độ sáng giảm bằng cách giảm giá trị màu. Bộ điều khiển không đọc lại được
  nên trạng thái là lựa chọn đã lưu; chưa từng chỉnh thì không đụng đèn.
  `deckpanelctl rgb`, `rgb on|off`, `rgb color <tên|RRGGBB>`, `rgb brightness <1-100>`,
  `rgb effect <static|breathing|rainbow|battery>` (vẫn nhận `cycle`, `tinh`, `tho`, `cau-vong`, `pin` và tên màu tiếng Việt). Hiệu ứng "theo % pin": xanh lá trên 50%,
  vàng 21–50%, đỏ từ 20% trở xuống; daemon kiểm tra mỗi phút. Cầu vồng chỉ có
  3 mức sáng.
- **Tuỳ chọn firmware** (`boot_sound`, `mcu_powersave` trong
  `class/firmware-attributes/asus-armoury/attributes`): công tắc trong tab Hệ thống
  hoặc `deckpanelctl firmware [boot-sound|mcu-powersave on|off]`. Ghi qua daemon,
  không lưu vào `config.toml` vì firmware tự nhớ.
- **Xoay màn hình máy** (chỉ panel tích hợp eDP, qua `kscreen-doctor` bằng quyền
  người dùng): chọn Ngang/Trái/Ngược/Phải trong tab Nhanh. Sau khi xoay phải bấm
  Xác nhận trong 10 giây, nếu không sẽ tự trả lại hướng cũ; đóng bảng khi chưa xác
  nhận cũng trả lại hướng cũ.
- **Chế độ tay cầm / Chuột + phím** (InputPlumber `CompositeDevice0`): chọn trong
  tab Nhanh hoặc `deckpanelctl input-mode [gamepad|mouse]`. Daemon nạp profile riêng
  `/var/lib/deckpanel/inputplumber-mouse-keyboard.yaml` (giữ chuột/WASD đồng thời
  phát `ui_*` để nút Armoury vẫn mở bảng và tay cầm vẫn điều hướng bảng), nhớ đúng
  target/profile trước đó để trả lại, rollback nếu lỗi giữa chừng. Chế độ không lưu
  qua khởi động: daemon trả về tay cầm khi khởi động, dừng, sau ngủ dậy và khi
  `deckpanel-agent` mất kết nối; `deckpanelctl input-mode gamepad` trả về tay cầm.
- **MangoHud**: công tắc hiện/ẩn trong tab Nhanh thêm/bỏ dòng `no_display` trong
  `~/.config/MangoHud/MangoHud.conf` (giữ nguyên mọi dòng khác, ghi nguyên tử). Chỉ
  tác dụng với game chạy kèm MangoHud.

## Cài từ mã nguồn (install.sh)

```bash
cargo build --release --locked
sudo packaging/install.sh
```

`install.sh` cài binary vào `/usr/local/bin`, unit vào `/etc/systemd/system` và
`/etc/systemd/user`, D-Bus conf vào `/etc/dbus-1/system.d`, polkit vào
`/usr/share/polkit-1/actions`, desktop vào `/usr/local/share/applications`.

Gỡ cài đặt mà vẫn giữ cấu hình:

```bash
sudo packaging/install.sh --uninstall
```

Lệnh này disable service, gỡ đủ 9 file đã cài và reload systemd/D-Bus; nó **không**
đụng `/var/lib/deckpanel` (preset, cấu hình quạt, TDP đã lưu). Muốn xoá hẳn cấu hình:
`sudo rm -rf /var/lib/deckpanel`.

## Gói Arch (`packaging/arch/PKGBUILD`)

PKGBUILD gọi `cargo build --release --locked` ngay trên checkout local (không tự
tải nguồn, không `cargo update`) và cài vào đường dẫn chuẩn của gói:

- binary: `/usr/bin/{deckpaneld,deckpanelctl,deckpanel-ui,deckpanel-agent}`
- unit: `/usr/lib/systemd/system/deckpaneld.service`, `/usr/lib/systemd/user/deckpanel-agent.service`
- D-Bus conf: `/usr/share/dbus-1/system.d/io.github.deckpanel.conf`
- polkit: `/usr/share/polkit-1/actions/io.github.deckpanel.policy`
- desktop: `/usr/share/applications/deckpanel.desktop`

Unit được sửa `ExecStart` sang `/usr/bin` lúc đóng gói; các file nguồn trong `packaging/`
vẫn dành cho `install.sh`. Việc bật service làm bằng file `.install` của gói (không
dùng symlink trong gói): `post_install` chạy `systemctl enable --now deckpaneld.service`
và `systemctl --global enable deckpanel-agent.service`; `post_upgrade` chỉ `try-restart`
daemon (không bật lại service người dùng đã tắt) và restart agent trong các phiên có
`graphical-session.target` đang active; `pre_remove` dừng/disable cả hai trước khi gỡ;
`post_remove` chạy `daemon-reload` cho systemd người dùng. Không script nào xoá
`/var/lib/deckpanel`.

Build và cài:

```bash
cd packaging/arch
makepkg -f
sudo pacman -U deckpanel-0.1.0-6-x86_64.pkg.tar.zst
```

Nếu vừa cài bằng `install.sh`, gỡ bản đó trước để tránh hai bản cùng chạy:

```bash
sudo packaging/install.sh --uninstall
cd packaging/arch && makepkg -f
sudo pacman -U deckpanel-*.pkg.tar.zst
# Gói tự bật daemon và khởi động lại agent của phiên đang mở; kiểm tra lại:
deckpanelctl doctor
```

Cập nhật: build lại và `sudo pacman -U ...` (script `.install` tự restart daemon).
Gỡ gói: `sudo pacman -Rns deckpanel` (giữ nguyên `/var/lib/deckpanel`); muốn xoá cấu
hình thì `sudo rm -rf /var/lib/deckpanel`.
