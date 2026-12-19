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

- Tự đổi preset và chế độ tay cầm theo game đang chạy: chủ máy chưa cần (19/12/2026),
  muốn được nhắc lại sau này.
- Màu đèn riêng từng bên và hẹn giờ tắt đèn.
- Xoay màn hình ngoài.
- Game Mode của Steam (cần plugin Decky riêng): chủ máy hiện không cần.

## Đã thử trên máy thật (19/12/2026)

- Cài bằng `packaging/install.sh`; daemon chạy dưới systemd, ghi được TDP, chế độ điện, giới hạn sạc trong sandbox (ghi lại đúng giá trị đang có).
- `InterceptMode` = 2 khi bảng mở, về 0 khi đóng và khi giao diện bị kill.
- Bảng nổi đè lên game, đọc đủ công suất, nhiệt độ, pin, quạt. Giao diện khoảng 18 MB, daemon khoảng 5 MB, không tốn CPU khi đứng yên.

## Cần thử tiếp

- Bấm D-pad, A, B thật xem InputPlumber có phát `ui_*` như đã đọc trong binary.
- Ngủ rồi dậy: preset đang chọn có được áp lại.
- Đổi chế độ điện có xoá TDP không; `steamos-manager` có ghi đè không.
- Cảm ứng trên màn hình máy; thời gian mở.
- Đèn RGB: đổi màu/độ sáng bằng `deckpanelctl rgb` hoặc UI, khởi động/ngủ dậy áp lại.
- Công tắc firmware `boot-sound` và `mcu-powersave` trong tab Hệ thống.
- Xoay eDP trái/phải/ngược: bấm xác nhận trong 10 giây và trường hợp không xác nhận.
- Chế độ chuột + phím: nút Armoury mở bảng, D-pad/A/B điều hướng bảng, trả về tay cầm
  bằng UI hoặc `deckpanelctl input-mode gamepad`, và trả về khi dừng agent/ngủ dậy.
- MangoHud: bật/tắt hiện overlay trong game chạy kèm MangoHud.

## Lưu ý build

`Cargo.lock` ghim `winit-core` 0.31.0-beta.2: bản mới hơn làm `iced_layershell` 0.19.1 không biên dịch. Đừng chạy `cargo update` bừa.

## Chỉnh nhanh: độ sáng, âm lượng, Wi-Fi, Bluetooth

Cả bốn chạy trong `deckpanel-ui` (quyền user). Không sửa `deckpaneld`, `deckpanel-ipc`, không thêm crate ngoài, không `cargo update`.
Chúng vẫn dùng được khi daemon tắt. Module mới `crates/deckpanel-ui/src/quick.rs` (hoặc thư mục `quick/`), worker chạy trên thread riêng
để không chặn lệnh TDP/intercept. Backend nằm sau trait, có bản giả trong bộ nhớ. **Bản giả được dùng tự động khi có `--session-bus`
hoặc `--sysfs-root` khác `/sys`**, và trong test: test không bao giờ đổi độ sáng, âm lượng, sóng thật.

Dòng trong bảng, đặt trên cùng: `Brightness`, `Volume`, `Wifi`, `Bluetooth`, rồi các dòng cũ.

### Phần 1: độ sáng và âm lượng

- Độ sáng: chỉ màn hình máy. Đọc `<sysfs>/class/backlight/<dev>/{brightness,max_brightness}` (đọc `brightness`, fallback
  `actual_brightness`); nhiều thiết bị thì ưu tiên nối với connector eDP/LVDS/DSI, rồi `type` raw > platform > firmware, rồi tên.
  Ghi bằng logind trên system bus: `org.freedesktop.login1.Session.SetBrightness("backlight", dev, raw)` tại
  `/org/freedesktop/login1/session/auto`; lỗi thì thử session trong property `Display` của `/org/freedesktop/login1/user/self`.
  Không cho xuống 0: tối thiểu `max(max/100, 1)`. Đồng bộ thay đổi bên ngoài bằng nhịp telemetry 1s đã có, chỉ gửi khi đổi.
  Phần đọc sysfs và hàm quy đổi % ↔ raw nằm trong `deckpanel-core`.
- Âm lượng: `wpctl get-volume|set-volume -l 1.0|set-mute @DEFAULT_AUDIO_SINK@` với `LC_ALL=C`. Đồng bộ bằng một tiến trình
  `pactl subscribe` (`LC_ALL=C`), chỉ đọc lại khi có sự kiện `sink` hoặc `server` (không phải `sink-input`), gộp ~40ms.
  Đóng bảng thì `kill` + `wait`. Thiếu `pactl` thì chỉ mất đồng bộ; `pactl` tự thoát thì chờ 2s rồi chạy lại.
  Lệnh ngắn có timeout 2s, quá hạn thì `kill` + `wait`, không để zombie.
- Kéo thanh trượt: chỉ giữ giá trị mới nhất, hai lần ghi cách nhau ≥ 50ms, luôn ghi giá trị cuối (kể cả khi đóng bảng ngay).
  Trong ~350ms sau lần chỉnh, giá trị từ ngoài không ghi đè thanh đang kéo.
- Tay cầm: trái/phải ±5%; A ở dòng âm lượng là tắt/bật tiếng; cảm ứng kéo bước 1%.
- Không có đèn nền hoặc âm thanh: dòng hiện mờ, không gửi lệnh.

### Phần 2: Wi-Fi và Bluetooth

- Wi-Fi: NetworkManager qua D-Bus (zbus), property `WirelessEnabled` (ghi), `WirelessHardwareEnabled` (false = khoá phần cứng).
  Nghe `PropertiesChanged` và `NameOwnerChanged`, không poll.
- Bluetooth: BlueZ `org.bluez.Adapter1.Powered`, tìm adapter bằng `GetManagedObjects`. Nghe `PropertiesChanged`,
  `InterfacesAdded/Removed`, `NameOwnerChanged`. Khi bật mà bị rfkill soft-block thì chạy `rfkill unblock bluetooth`
  (có timeout) trước; hard-block thì báo và không bật.
- Tay cầm: A đảo trạng thái, trái tắt, phải bật. Đang chuyển trạng thái thì bỏ lệnh trùng (tối đa 3s).
- Không có adapter hoặc dịch vụ tắt: hiện "Không có", không gửi lệnh. Lỗi thì hiện thông báo và đọc lại trạng thái thật.
- Ghi chú hiện thực: adapter Wi-Fi nhận qua `NetworkManager.GetDevices` + `DeviceType == 2`; `rfkill` đọc trong `deckpanel-core` (`Sysfs::rfkill`); gọi D-Bus có timeout 2s; UI dùng công tắc cảm ứng (`toggler`).

## Nút nguồn: Ngủ, Khởi động lại, Tắt máy

Một dòng `Row::Power` ở cuối bảng (sau Screen): `Ngủ | Khởi động lại | Tắt máy`, mặc định chọn Ngủ, trái/phải đổi nút.
Đi qua `deckpaneld` (root): `login1.Manager.{Suspend,Reboot,PowerOff}WithFlags` với `SD_LOGIND_SKIP_INHIBITORS = 1 << 4`
(từ systemd 257 inhibitor `block` chặn cả root). Polkit action riêng `io.github.deckpanel.power` (`allow_active=yes`).

- D-Bus: `ListInhibitors() -> a(ssssuu)` hoặc DTO tương đương (chỉ đọc), `PowerAction(action)` với `suspend|reboot|power-off`.
- Xác nhận: hai lần bấm. Lần 1 lấy danh sách đang chặn (bỏ `delay`, bỏ `handle-*`/`idle`; Ngủ xét `sleep`, hai nút kia xét
  `shutdown`) và hiện tối đa 3 dòng `who: why`. Lần 2 mới thực thi. Bỏ qua lần bấm trong 400ms đầu; hết hạn sau 5s;
  đổi nút, rời dòng, thao tác khác hoặc B/Esc thì huỷ (B/Esc khi đang xác nhận không đóng bảng).
  Nút A của tay cầm (`ui_accept`) chỉ tính sườn lên, giữ nút không thành hai lần.
- Đang cập nhật (`/var/lib/pacman/db.lck` tồn tại, hoặc inhibitor block của pacman/fwupd/packagekit): Ngủ chỉ cảnh báo đỏ;
  Khởi động lại và Tắt máy bị daemon từ chối, giao diện báo lý do.
- KDE chặn ngủ thủ công không phải logind inhibitor, gọi logind là vượt được.
- Trước khi gọi: giao diện ghi nốt TDP/độ sáng/âm lượng đang chờ và nhả intercept; daemon cũng nhả intercept của người gọi.
  Thành công thì đóng bảng; lỗi thì giữ bảng, lấy lại intercept, hiện lỗi.
- Tắt/khởi động lại qua logind không qua hộp thoại của KDE: tài liệu chưa lưu sẽ mất.
- **Không bao giờ gọi logind thật khi thử:** daemon dùng backend giả khi `--session-bus` hoặc `--sysfs-root != /sys`;
  giao diện cũng không gửi lệnh nguồn tới daemon khi `--sysfs-root != /sys` mà không có `--session-bus`.

## 7 tính năng tiếp theo

Thiết kế chi tiết: [THIET-KE-7-TINH-NANG.md](THIET-KE-7-TINH-NANG.md). Làm theo thứ tự gói G1..G7.


## Đèn RGB, tuỳ chọn firmware, xoay màn hình, chuột + phím, MangoHud

- **RGB** (`class/leds/ally:rgb:joystick_rings`): daemon ghi `multi_intensity` (4 số thập
  phân 0xRRGGBB cho 4 vùng) và `brightness` 0..255 dưới khoá phần cứng sẵn có.
  `Config.rgb: Option<RgbConfig>`: `None` = chưa từng chỉnh, mọi đường restore bỏ qua
  để không đụng đèn; daemon áp lại cấu hình sau khởi động và sau ngủ dậy. Đường dẫn
  LED và firmware-attributes đều là symlink vào `/sys/devices`, nằm trong
  `ReadWritePaths=/sys/devices` của unit.
- **Firmware**: `boot_sound`/`mcu_powersave` đọc/ghi qua daemon, không lưu config.
- **Xoay màn hình**: chỉ eDP/LVDS/DSI, qua `DisplayBackend`/`kscreen-doctor`; xoay xong
  chờ xác nhận 10 giây, quá hạn tự trả hướng cũ; đóng bảng khi chưa xác nhận cũng trả
  hướng cũ. Màn ngoài không có nút xoay.
- **InputPlumber**: profile riêng có cả mapping chuột/WASD lẫn `ui_up/down/left/right/accept/back/l1/r1`
  và `ui_quick`; daemon lưu target id + profile path trước khi đổi, rollback khi lỗi,
  trả lại đúng target/profile cũ khi thoát/ngủ/dừng/agent mất kết nối, và dọn profile
  riêng còn sót khi khởi động. Không lưu chế độ vào config.
- **MangoHud**: sửa `~/.config/MangoHud/MangoHud.conf` ở phía UI, chỉ thêm/bỏ dòng
  `no_display`, giữ nguyên dòng khác, ghi file tạm cùng thư mục rồi rename; backend giả
  tự bật khi có `--session-bus` hoặc `--sysfs-root != /sys` nên test không chạm file thật.
