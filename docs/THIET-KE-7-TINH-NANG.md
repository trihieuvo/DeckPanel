# Thiết kế 7 tính năng tiếp theo (Neon)

Thiết kế dưới đây dựa trên khảo sát trực tiếp mã nguồn [DeckPanel](..) (`HEAD 4cfabec`), hệ thống thật trên **ROG Ally RC71L** (CachyOS, kernel `7.3.9-1-cachyos-deckify`, KDE Plasma 6.8 Wayland), và không yêu cầu thêm crate ngoài hay `cargo update` (giữ nguyên `Cargo.lock` và `winit-core` 0.31.0-beta.2).

---

## Tổng quan kiến trúc & tương thích ngược

- **Tương thích `config.toml`**: Mọi trường mới trong `Config` và `Preset` bắt buộc dùng `#[serde(default)]` để đọc trọn vẹn `/var/lib/deckpanel/config.toml` hiện có.
- **Tương thích D-Bus `State`**: Giữ nguyên chữ ký `GetState() -> State` trên `io.github.deckpanel.Daemon1` để không phá client cũ; mỗi nhóm phần cứng mới thêm **method + DTO riêng** (additive-only) trên cùng interface.
- **Sandbox `deckpaneld.service`**: Đã kiểm chứng toàn bộ symlink sysfs mới (`hwmon7`, `drm/card1/device`, `cpufreq/boost`, `BAT0`, `AC0`) đều trỏ về `/sys/devices/...`, nằm sẵn trong `ReadWritePaths=/sys/devices /sys/firmware/acpi` của [deckpaneld.service](../packaging/deckpaneld.service) — **không cần mở rộng quyền sandbox**.
- **Tách phụ thuộc DE/WM sau trait**: Toàn bộ phần KDE (`kscreen-doctor`, `org.kde.kwin.VirtualKeyboard`, `spectacle`, kiểm tra `PowerDevil`) nằm ở `deckpanel-ui` / `deckpanel-agent` sau trait, tự chuyển sang fake backend khi `--session-bus` hoặc `--sysfs-root != /sys` và trong test.
- **Bố cục UI mới (3 tab chuyển bằng LB/RB)**:
  - Đã kiểm chứng nhị phân `/usr/bin/inputplumber` phát sự kiện **`ui_l1`** (LB) và **`ui_r1`** (RB) qua `org.shadowblip.Input.DBusDevice.InputEvent`.
  - Ánh xạ thêm `NavAction::PrevTab` (`ui_l1`, phím `[` / `PageUp`) và `NavAction::NextTab` (`ui_r1`, phím `]` / `PageDown` / `Tab`) trong [input.rs](../crates/deckpanel-ui/src/input.rs) và [ui.rs](../crates/deckpanel-ui/src/ui.rs).
  - Ghim cố định trên cùng: Header + **thanh tóm tắt 1 dòng** (`79% • ~2g15p • 9.3W • 54°C • 3200 RPM` + banner cảnh báo pin yếu khi `<= 20%` đang xả) + **thanh 3 tab** cảm ứng:
    1. **Nhanh**: Độ sáng, Âm lượng, Đầu ra âm thanh, Tắt/bật Micro, Tần số quét 60/120 Hz + VRR, Wi-Fi, Bluetooth, Công cụ (`Bàn phím ảo` | `Chụp màn hình`).
    2. **Hiệu năng**: Preset, TDP (+ SPL/SPPT/FPPT), Chế độ điện, CPU Boost, Khoá xung GPU, Đường cong quạt (+ trình sửa 8 điểm), Lưu/Thêm/Xoá preset.
    3. **Hệ thống**: Chi tiết Pin & thời gian còn lại, Giới hạn sạc, Tự đổi preset khi cắm/rút sạc, Chọn màn hình mở bảng, Nút nguồn, Thẻ thông số chi tiết (APU, nhiệt, pin, 2 quạt).

---

## (a) Thiết kế chi tiết từng tính năng & mục kèm theo

### 0. Khôi phục thiết lập sau reboot/resume & kiểm chứng `steamos-manager`

**Khôi phục thiết lập (`Config` + `restore_all`)**:
- Hiện tại [service.rs](../crates/deckpaneld/src/service.rs) chỉ khôi phục `config.active`, nên TDP chỉnh tay (`active = None`), `profile` chỉnh tay và `charge_limit` bị mất sau reboot/resume.
- Bổ sung vào `Config` (`#[serde(default)]`):
  - `last_watts: Option<Watts>` (cập nhật khi `set_tdp`, `set_power_limits`, `apply_preset`)
  - `last_profile: Option<Profile>` (cập nhật khi `set_profile`, `apply_preset`)
  - `charge_limit: Option<u8>` (cập nhật khi `set_charge_limit`)
  - `fan: FanConfig`, `ac_policy: AcPolicyConfig`, `cpu_boost: Option<bool>`, `gpu_clock_mhz: Option<u32>`
- Thay `restore_active()` bằng `restore_all()` (chạy khi khởi động và sau `PrepareForSleep(false)` + `RESUME_SETTLE = 1500ms`) theo thứ tự **bắt buộc**:
  1. Nếu `ac_policy.enabled`: đọc `AC*/online`, chọn preset tương ứng (nếu tồn tại) làm mục tiêu.
  2. Đặt `platform_profile` (từ preset mục tiêu hoặc `last_profile`).
  3. Chờ `PROFILE_SETTLE = 250ms` (EC ASUS reset TDP và tắt custom fan curve khi đổi profile).
  4. Áp `watts` (từ preset mục tiêu hoặc `last_watts`).
  5. Áp `fan` (nếu `mode != Auto`: ghi 8 điểm rồi ghi `pwm*_enable = 1`).
  6. Áp `charge_limit` (nếu `Some`).
  7. Áp `cpu_boost` (nếu `Some`).
  8. Áp `gpu_clock_mhz` (nếu `Some`).
  - Các bước 4–8 độc lập best-effort: lỗi ở một bước chỉ log stderr, không chặn các bước sau.

**Kiểm chứng `steamos-manager` trên máy thật**:
- Cả `steamos-manager.service` (system `-r`, PID 887) và user (PID 3493) đang chạy. Cấu hình `/usr/share/steamos-manager/devices/rog-ally.toml` khai báo điều khiển cùng các nút sysfs: `asus-armoury` (TDP), `asus-wmi` (`platform_profile`), `acpi_sb` (`charge_control_end_threshold`), `amdgpu` (`pp_od_clk_voltage`), `cpufreq/boost`. **Không** cấu hình fan trên RC71L (`FanControlState = 0`).
- Nhật ký `journalctl -b` cho thấy: lúc boot (`13:55:08`), `steamos-manager` **không tự ghi đè sysfs**; nhưng lúc `13:55:18` khi Steam client khởi động, chính Steam gọi D-Bus vào `steamos-manager` (`SetManualGpuClock` lỗi `EINVAL` do GPU ở `auto`; `SetTdpLimit` lỗi `TDP limiting not active` do profile đang là `balanced`).
- **Kết luận & hướng xử lý**:
  - **Không** tắt/xoá `steamos-manager` trong `install.sh` (sẽ hỏng Gamescope/Game Mode).
  - Trong Desktop, `deckpaneld` luôn đọc trực tiếp sysfs cho các hàm `Get*State` (không tin cache mù quáng), lắng nghe thay đổi từ `power-profiles-daemon` để áp lại quạt, và ghi chú trong README tắt thanh trượt TDP/GPU trong Steam Desktop (hoặc người dùng tự `systemctl --user mask steamos-manager` nếu không dùng Game Mode).

---

### 1. Đường cong quạt (`asus_custom_fan_curve`)

- **Cơ chế đã kiểm chứng trên RC71L & mã nguồn `asus-wmi.c`**:
  - Thiết bị hwmon `name == "asus_custom_fan_curve"` (`hwmon7`), có **2 quạt**: `pwm1` (CPU) và `pwm2` (GPU), mỗi quạt có `pwm{N}_enable` và 8 cặp `pwm{N}_auto_point{1..8}_{temp,pwm}`.
  - Đơn vị thật đã kiểm chứng: `temp` là **°C nguyên** (`40, 45, 55...`), `pwm` là **0..=255** (`10, 20, 66...`; đổi `% ↔ pwm`: `((pct * 255 + 50) / 100)` và `((pwm * 100 + 127) / 255)`).
  - Ngữ nghĩa `pwm{N}_enable` trong `fan_curve_enable_store`:
    - `1`: Bật đường cong tuỳ chỉnh (`enabled = true`), kiểm tra hợp lệ và ghi xuống EC qua WMI.
    - `2`: Tắt đường cong tuỳ chỉnh (`enabled = false`), trả về tự động của firmware, giữ điểm trong cache driver.
    - `3`: Nạp lại đường cong mặc định nhà sản xuất (`fan_curve_get_factory_default`) cho profile hiện tại và đặt `enabled = false` (tự động).
  - **Hành vi quan trọng**: Ghi bất kỳ `pwm{N}_auto_point*_temp` hoặc `_pwm` nào sẽ đặt `data->enabled = false` trong driver và **chưa gửi xuống EC**. Bắt buộc ghi đủ 8 điểm (16 file/quạt) **trước**, sau đó mới ghi `1` vào `pwm{N}_enable`.
  - Đổi `platform_profile` hoặc resume sẽ khiến `asus-wmi`/EC tắt custom curve.
- **Chế độ & sàn an toàn nhiệt**:
  - 4 chế độ (`FanMode`): `Auto`, `Quiet` (Yên tĩnh), `Cool` (Mát), `Custom` (Tuỳ chỉnh).
  - 8 mốc nhiệt độ mặc định (cố định trong UI để dễ chỉnh): `[35, 45, 55, 65, 75, 80, 85, 90]` °C.
    - `Quiet`: `[5, 10, 18, 28, 45, 60, 78, 95]` %
    - `Cool`: `[20, 30, 45, 60, 75, 85, 95, 100]` %
    - `Custom` mặc định ban đầu: `[10, 18, 28, 42, 58, 72, 85, 100]` %
  - **Sàn an toàn cứng** (`enforce_fan_safety` trong `deckpanel-core`, luôn chạy trước khi lưu lẫn trước khi ghi sysfs):
    - `temp >= 70°C` ⇒ `pct >= 30%`; `temp >= 80°C` ⇒ `pct >= 55%`; `temp >= 90°C` ⇒ `pct >= 80%`; `temp >= 95°C` ⇒ `pct = 100%`.
    - Bắt buộc đơn điệu không giảm (`t[i] <= t[i+1]`, `p[i] <= p[i+1]`), `30 <= t[0]`, `85 <= t[7] <= 95`.
  - Áp dụng đồng thời cho **tất cả kênh `pwm{N}` hiện có** (`pwm1` và `pwm2`) để không bỏ quên quạt GPU.
- **Quyền & D-Bus / Config**:
  - Chạy trong **`deckpaneld` (root)**, bảo vệ bằng `POLKIT_ACTION` (`io.github.deckpanel.control`).
  - `Config`: `#[serde(default)] pub fan: FanConfig` (`mode: FanMode`, `custom: [(u8, u8); 8]`).
  - D-Bus trên `io.github.deckpanel.Daemon1`:
    - `GetFanState() -> FanStateDto` (`available: bool`, `mode: String`, `active_points: Vec<(u8, u8)>`, `custom_points: Vec<(u8, u8)>`)
    - `SetFanMode(mode: &str) -> ()` (`auto|quiet|cool|custom`)
    - `SetCustomFanCurve(points: Vec<(u8, u8)>) -> Vec<(u8, u8)>` (trả về điểm sau khi clamp theo sàn an toàn & áp dụng luôn chế độ `custom`).
  - **Áp lại tự động**:
    - Sau mọi `set_profile`, `apply_preset`, `restore_all` (sau `PROFILE_SETTLE`).
    - Theo dõi tín hiệu D-Bus `PropertiesChanged` (`ActiveProfile`) của `org.freedesktop.UPower.PowerProfiles` trong [signals.rs](../crates/deckpaneld/src/signals.rs) (không poll): nếu đổi profile từ ngoài và `fan.mode != Auto`, chờ 250ms rồi áp lại.
  - **Khi dừng/gỡ daemon**: Trong `Service::shutdown()`, nếu `fan.mode != Auto`, ghi `3` (fallback `2` nếu `EINVAL`) vào `pwm*_enable` để trả về tự động an toàn.
- **UI (Tab Hiệu năng)**:
  - Hàng `FanMode`: 4 nút `Tự động | Yên tĩnh | Mát | Tuỳ chỉnh`.
  - Khi chọn `Tuỳ chỉnh`, hiện thẻ `FanCurve`: 8 cột/chip ứng với 8 mốc °C và `%`.
    - Cảm ứng: chạm chip chọn mốc, kéo thanh trượt (bước 5%, tự kẹp sàn an toàn & láng giềng), debounce 500ms rồi gửi `SetCustomFanCurve`.
    - Tay cầm: Trái/Phải chọn mốc 1..8, bấm `A` vào chế độ chỉnh mốc (khi đang chỉnh: Trái/Phải ±5%, `B` thoát chỉnh mà không đóng bảng).
- **Trường hợp lỗi & test sysfs giả**:
  - Không có `hwmon*/name == asus_custom_fan_curve` ⇒ `available = false`, UI hiện "Không hỗ trợ", daemon trả `InvalidArgs`/`Failed` rõ ràng.
  - Ghi lỗi giữa chừng (ví dụ `EINVAL` ở `pwm1_enable = 1`) ⇒ fallback ghi `3` (hoặc `2`) trả Auto và báo lỗi.
  - Test sysfs giả: tạo cây `class/hwmon/hwmon7/{name,pwm1_enable,pwm2_enable,pwm{1,2}_auto_point{1..8}_{temp,pwm}}`, kiểm chứng thứ tự ghi điểm trước rồi mới `pwm*_enable = 1`, sàn an toàn nâng điểm vi phạm, đổi profile áp lại curve, `shutdown()` ghi `3`.

---

### 2. Tự đổi preset khi cắm/rút sạc

- **Cơ chế đã kiểm chứng (không poll)**:
  - Lắng nghe tín hiệu D-Bus `PropertiesChanged` trên `org.freedesktop.UPower` (`/org/freedesktop/UPower`, thuộc tính `OnBattery: bool`) trong `deckpaneld/src/signals.rs`.
  - Khi nhận sự kiện: debounce **500ms** (tránh nhấp nháy lúc sạc USB-C PD thương lượng công suất), đọc xác nhận `sysfs.on_ac()` (`class/power_supply/AC*/online`, fallback `!OnBattery`). Chỉ áp preset khi trạng thái `on_ac` thực sự đổi so với trạng thái đã xử lý trước đó.
  - Khi boot/resume (`restore_all`): nếu bật, kiểm tra `on_ac` hiện tại để xử lý trường hợp cắm/rút sạc trong lúc máy ngủ.
- **Quyền & D-Bus / Config**:
  - Chạy trong **`deckpaneld` (root)**, kiểm tra `POLKIT_ACTION`.
  - `Config`: `#[serde(default)] pub ac_policy: AcPolicyConfig` (`enabled: bool`, `ac_preset: Option<String>`, `battery_preset: Option<String>`). Khi `Config::remove(name)` xoá preset, tự xoá tham chiếu nếu trùng `ac_preset`/`battery_preset`.
  - D-Bus:
    - `GetAcPolicy() -> AcPolicyDto` (`enabled: bool`, `ac_preset: String`, `battery_preset: String`, `on_ac: i8` với `-1` không rõ / `0` pin / `1` sạc)
    - `SetAcPolicy(enabled: bool, ac_preset: &str, battery_preset: &str) -> ()` (chuỗi rỗng = không đổi cho nguồn đó; tên khác phải tồn tại trong `presets`).
- **UI (Tab Hệ thống)**:
  - Công tắc bật/tắt `Tự đổi preset theo nguồn điện`.
  - 2 hàng chọn preset: `Khi cắm sạc` và `Khi dùng pin` (Trái/Phải hoặc chạm để xoay vòng `Không đổi` + danh sách preset hiện có).
- **Trường hợp lỗi & test**:
  - Thiếu UPower trên system bus ⇒ chỉ log cảnh báo, không crash, không poll.
  - Preset gán bị xoá ⇒ tự về `None`, không báo lỗi lúc cắm sạc.
  - Test: gọi trực tiếp `service.on_power_source_changed(true/false)` trên sysfs giả với `AC0/online`, kiểm chứng áp đúng preset + fan curve + lưu `active`.

---

### 3. Tần số quét 60/120 Hz và VRR

- **Cơ chế đã kiểm chứng trên KDE Plasma 6.8 Wayland**:
  - `kscreen-doctor -o` (với `LC_ALL=C`, `NO_COLOR=1`) trả về đầy đủ output (`DP-2`, `eDP-1`), danh sách mode có ID (`36:1600x900@119.95*`, `35:1600x900@59.95`, `27:1920x1080@120.00!`, `28:1920x1080@60.00`...) và dòng `Vrr: Automatic|Always|Never|incapable`.
  - **Điểm quan trọng đã phát hiện trên máy thật**: `eDP-1` đang chạy `1600x900@119.95`, và `DP-2` đang nối ngoài ở `60Hz` + `Vrr: incapable`. Do đó:
    - **Không** hardcode `1920x1080`: luôn tìm mode cùng `WxH` với mode hiện tại (`*`) có tần số gần `60.0` Hz (`58.5..61.5`) và `120.0` Hz (`118.5..121.5`), rồi gọi `kscreen-doctor output.<name>.mode.<mode_id>`.
    - VRR: gọi `kscreen-doctor output.<name>.vrrpolicy.<never|automatic|always>` (chỉ cho phép khi `Vrr != incapable`).
    - Không thêm `serde_json`: parse text stdout của `kscreen-doctor -o` (lọc ANSI escape nếu có, bỏ qua stderr như cảnh báo `qt.accessibility.atspi`).
  - Mặc định nhắm vào màn hình tích hợp (`eDP-*`/`LVDS-*`/`DSI-*`) theo `ScreenPref` (hoặc output đang mở bảng), hiển thị rõ tên output trên thẻ (VD: `Màn hình (eDP-1)`).
- **Quyền & kiến trúc đa DE/WM**:
  - Chạy ở **user (`deckpanel-ui`)**, gọi từ worker thread (`quick/`) với `COMMAND_TIMEOUT = 2s` (kill+reap chống zombie). Không cần `deckpaneld`.
  - Sau trait `DisplayBackend` (`crates/deckpanel-ui/src/display.rs`):
    - `KScreenBackend` (KDE Plasma), sẵn sàng cắm `WlrRandrBackend` / `HyprctlBackend` / `XrandrBackend` sau này.
    - `FakeDisplayBackend` tự kích hoạt khi `--session-bus` hoặc `--sysfs-root != /sys` và trong test.
- **UI (Tab Nhanh)**:
  - Hàng `Tần số quét`: nút `60 Hz | 120 Hz` (ẩn/mờ mức nào không có trong mode của độ phân giải hiện tại; khoá trùng thao tác 1.5s khi đang chuyển).
  - Hàng `VRR`: `Tắt | Tự động | Luôn bật` (mờ với dòng "Không hỗ trợ" nếu `incapable`).
- **Trường hợp lỗi & test**:
  - Thiếu `kscreen-doctor` hoặc output mất kết nối ⇒ hiện mờ "Không hỗ trợ", không lỗi crash.
  - Lệnh fail/timeout ⇒ hiện `notice` lỗi và đọc lại trạng thái thật.
  - Test: unit test parser trên mẫu output thật của `kscreen-doctor -o` (gồm cả `DP-2` và `eDP-1`, chế độ `1600x900` và `1920x1080`, ANSI codes) + test `FakeDisplayBackend`.

---

### 4. CPU Boost và Khoá xung GPU

- **Cơ chế đã kiểm chứng trên RC71L**:
  - **CPU Boost**: `/sys/devices/system/cpu/cpufreq/boost` (`1`/`0`, hiện đang `1` dưới `amd-pstate-epp`). Fallback cho Intel: `/sys/devices/system/cpu/intel_pstate/no_turbo` (đảo ngược `0` = bật, `1` = tắt).
  - **Khoá xung GPU (`amdgpu`)**:
    - Tìm động `class/drm/card[0-9]+/device` có cả `power_dpm_force_performance_level` và `pp_od_clk_voltage` (**không** hardcode `card0` — máy thật là `card1`!).
    - Đã kiểm chứng `pp_od_clk_voltage` trên RC71L trả về `OD_SCLK: 0: 800Mhz, 1: 2700Mhz` và `OD_RANGE: SCLK: 800Mhz 2700Mhz`.
    - **Trình tự ghi khoá xung `mhz`** (kẹp chặt trong `OD_RANGE` `[min, max]`):
      1. Ghi `"manual\n"` → `power_dpm_force_performance_level` (bắt buộc trước, nếu không kernel trả `EINVAL` như đã thấy ở log `steamos-manager`).
      2. Ghi `"s 0 {mhz}\n"` → `pp_od_clk_voltage`.
      3. Ghi `"s 1 {mhz}\n"` → `pp_od_clk_voltage`.
      4. Ghi `"c\n"` → `pp_od_clk_voltage`.
      - **Rollback khi lỗi ở bước 2–4**: best-effort ghi `"r\n"` → `"c\n"` vào `pp_od_clk_voltage` rồi `"auto\n"` vào `power_dpm_force_performance_level`.
    - **Trình tự mở khoá (`Auto`)**:
      1. Nếu đang `manual`: ghi `"r\n"` rồi `"c\n"` vào `pp_od_clk_voltage`.
      2. Ghi `"auto\n"` vào `power_dpm_force_performance_level`.
    - **Resume & Shutdown**:
      - Sau `PrepareForSleep(false)` + `RESUME_SETTLE = 1500ms`: nếu `config.gpu_clock_mhz == Some(mhz)`, áp lại theo đúng trình tự trên; nếu lỗi thì rollback về `auto`, log lỗi, **không retry lặp**.
      - Trong `Service::shutdown()`: best-effort trả GPU về `auto` (tránh kẹt xung thấp nếu người dùng tắt/gỡ daemon).
- **Quyền & D-Bus / Config**:
  - Chạy trong **`deckpaneld` (root)**, kiểm tra `POLKIT_ACTION`.
  - `Config`: `#[serde(default)] pub cpu_boost: Option<bool>`, `#[serde(default)] pub gpu_clock_mhz: Option<u32>`.
  - D-Bus:
    - `GetTuningState() -> TuningStateDto` (`cpu_boost_supported: bool`, `cpu_boost: bool`, `gpu_supported: bool`, `gpu_manual: bool`, `gpu_clock_mhz: u32`, `gpu_min_mhz: u32`, `gpu_max_mhz: u32`)
    - `SetCpuBoost(enabled: bool) -> ()`
    - `SetGpuClock(mhz: u32) -> u32` (`0` = Tự động; `> 0` = khoá xung, clamp vào `[min, max]`, trả về giá trị đã áp).
- **UI (Tab Hiệu năng)**:
  - `CpuBoost`: công tắc bật/tắt (`toggler`), tay cầm `A`/Trái/Phải.
  - `GpuClock`: công tắc/nút `Tự động | Khoá xung`; khi bật `Khoá xung`, hiện thanh trượt `min..=max` MHz (bước 50 MHz cảm ứng, ±100 MHz tay cầm), debounce 500ms giống TDP.
- **Trường hợp lỗi & test sysfs giả**:
  - Không có file `boost` hoặc `pp_od_clk_voltage` ⇒ `*_supported = false`, UI hiện mờ.
  - Test sysfs giả: kiểm chứng đọc `OD_RANGE` từ `card1`, thứ tự ghi `manual` → `s 0` → `s 1` → `c`, rollback về `auto` khi ghi `pp_od_clk_voltage` thất bại (file read-only), mở khoá ghi `r` → `c` → `auto`, và `shutdown()` trả `auto`.

---

### 5. Chọn đầu ra âm thanh & Tắt/bật micro

- **Cơ chế đã kiểm chứng trên PipeWire 1.6.12 + WirePlumber**:
  - Dùng `wpctl` (`LC_ALL=C`) để **không phụ thuộc cứng vào `pactl`** (giữ đúng nguyên tắc hiện tại của `PLAN.md`):
    - Liệt kê đầu ra: đọc `wpctl status`, **chỉ parse khối `Audio` → `├─ Sinks:`** (dừng ngay khi gặp `├─ Sources:` hoặc `Video`, tránh nhầm `Video/Sinks`!). Mỗi dòng `[* ] <id>. <tên> [vol: ...]` cho ra `(id: u32, name: String, is_default: bool)`.
    - Đổi đầu ra: `wpctl set-default <id>`.
    - Micro: đọc `wpctl get-volume @DEFAULT_AUDIO_SOURCE@` (tái dùng `parse_wpctl_volume` đã có trong [quick/mod.rs](../crates/deckpanel-ui/src/quick/mod.rs)) và bật/tắt tiếng bằng `wpctl set-mute @DEFAULT_AUDIO_SOURCE@ 1|0`.
  - Đồng bộ thời gian thực (không poll): mở rộng `pactl_sink_event` trong `quick/mod.rs` thành nhận `"sink" | "source" | "server"` (vẫn bỏ qua `sink-input`, `source-output`, `card`), gom debounce 40ms rồi đọc lại volume + sink list + mic state.
- **Quyền & kiến trúc**:
  - Chạy ở **user (`deckpanel-ui`)**, mở rộng `QuickBackend` / `QuickSnapshot` / `QuickCommand` trong `crates/deckpanel-ui/src/quick/`. Hoạt động ngay cả khi `deckpaneld` tắt.
- **UI (Tab Nhanh)**:
  - Ngay dưới hàng `Âm lượng`:
    - `AudioOutput`: hiển thị tên đầu ra đang chọn (cắt gọn nếu dài) + nút `<` / `>` (tay cầm Trái/Phải đổi ngay, cảm ứng bấm xoay vòng hoặc chạm tên sink).
    - `MicMute`: công tắc/nút `Micro: Đang bật / Đã tắt tiếng` (tay cầm `A` đảo trạng thái; mờ nếu không có source).
- **Trường hợp lỗi & test**:
  - Chỉ có 1 sink ⇒ hiển thị tên, vô hiệu nút chuyển. Không có source ⇒ hiện "Không có micro".
  - Sink rút đột ngột (tai nghe Bluetooth/HDMI) ⇒ `wpctl set-default` lỗi → báo `notice` và refresh danh sách sink thật.
  - Test: unit test parser `wpctl status` (có cả khối `Audio`, `Video`, `Settings`, Bluetooth, HDMI) + test `FakeBackend` và `Worker`.

---

### 6. Bàn phím ảo & Chụp màn hình (đóng bảng trước)

- **Trình tự đóng bảng chống race (bắt buộc)**:
  - Thêm `PostCloseAction` (`VirtualKeyboard`, `Screenshot`) trong `runtime` / `Ui`.
  - Khi bấm nút: ghi nhận `post_close_action`, gọi `app.request_close()` (flush slider, nhả `InterceptMode` qua `IoCommand::Shutdown`, đóng cửa sổ layer-shell).
  - Trong [main.rs](../crates/deckpanel-ui/src/main.rs), **sau khi `ui::run_layer_shell` / `run_floating` trả về** (bề mặt Wayland đã biến mất hoàn toàn), `runtime::shutdown_quick()` xong và đã gỡ socket single-instance:
    - Chờ settle ngắn: **50ms** cho bàn phím ảo (KWin trả focus về cửa sổ bên dưới), **150ms** cho chụp màn hình (compositor hoàn tất unmap bảng).
    - Thực thi qua trait `DesktopActions` (`crates/deckpanel-ui/src/desktop.rs`).
- **Cơ chế đã kiểm chứng trên KDE Plasma 6.8**:
  - **Bàn phím ảo** (`KdeDesktopActions::open_virtual_keyboard`):
    - Gọi D-Bus session bus tới `org.kde.KWin`, path `/VirtualKeyboard`, interface `org.kde.kwin.VirtualKeyboard` (đã kiểm chứng trên máy: `available=true`, hoạt động chung cho mọi OSK gắn vào KWin gồm `fcitx5-osk-kwin`, `plasma-keyboard`, `maliit-keyboard`):
      1. Đọc property `available` (nếu `false` → log/trả lỗi).
      2. Nếu `active == false`, đặt property `active = true`.
      3. Gọi method `forceActivate()` (bắt buộc để OSK hiện kể cả khi mở bằng tay cầm/chuột thay vì chạm).
    - Fallback cho DE khác (sau trait): `sm.puri.OSK0` hoặc `wvkbd-mobintl` nếu có.
  - **Chụp màn hình** (`KdeDesktopActions::take_screenshot`):
    - Đã kiểm chứng `/usr/bin/spectacle` có sẵn: chạy tách tiến trình (`spawn` với `Stdio::null()`) `spectacle --background --current` (`-b -m`: chụp màn hình hiện tại, lưu vào thư mục Screenshots chuẩn của KDE kèm thông báo gốc của Spectacle, không kéo rộng sang màn hình phụ `DP-2`).
    - Fallback cho DE khác (sau trait): `org.freedesktop.portal.Screenshot` hoặc `grim`.
- **Quyền & UI**:
  - User (`deckpanel-ui`). Fake backend khi `--session-bus` hoặc `--sysfs-root != /sys` (chỉ ghi nhận lệnh trong test, không mở OSK hay chụp màn thật).
  - Tab **Nhanh**, hàng `Tools`: 2 nút ngang `Bàn phím ảo` | `Chụp màn hình` (Trái/Phải chọn nút, `A` hoặc chạm để thực thi).
- **Trường hợp lỗi & test**:
  - Không có OSK/Spectacle ⇒ không treo tiến trình; nếu kích hoạt sau khi đóng bảng thất bại thì ghi stderr (hoặc gửi 1 thông báo lỗi ngắn nếu cần).
  - Test: kiểm chứng `App` sinh đúng `IoCommand::Shutdown` + lưu `PostCloseAction`, và `FakeDesktopActions` ghi nhận đúng hành động mà không gọi D-Bus/exec thật.

---

### 7. Thời gian pin còn lại & Cảnh báo pin yếu (không trùng PowerDevil)

- **Vấn đề thực tế đã kiểm chứng trên RC71L**:
  - `BAT0/power_now` trên EC ROG Ally có lúc trả về `0` hoặc `15000` (0.015 W), kéo theo `UPower` tính `TimeToEmpty = 5332560s` (~61 ngày!), trong khi `BAT0/energy_now` (`22.22 Wh`), `BAT0/energy_full` (`28.29 Wh`), `capacity` (`79%`), `status` (`Discharging`) đúng.
- **Cơ chế đo thời gian pin còn lại**:
  - Nguồn ưu tiên 1 (user, không poll): `deckpanel-ui` lắng nghe `PropertiesChanged` trên `org.freedesktop.UPower` (`/org/freedesktop/UPower/devices/DisplayDevice`, fallback `battery_BAT0`) lấy `TimeToEmpty`, `TimeToFull`, `EnergyRate`, `State`.
  - Nguồn dự phòng (và cho test sysfs giả): mở rộng `deckpanel_core::Telemetry` thêm `battery_status: Option<BatteryStatus>` (`Charging | Discharging | Full | NotCharging`) và `battery_time_secs: Option<u64>` (đọc `time_to_empty_now`/`time_to_full_now` hoặc tính `energy_now * 3600 / power_now` khi `power_now >= 500_000` µW).
  - **Bộ lọc giá trị ảo (bắt buộc)**: chỉ hiển thị thời gian khi `60 <= secs <= 48 * 3600` (1 phút..48 giờ) và công suất xả/sạc `>= 0.5 W`; ngoài ngưỡng trả về `None` (hiển thị `—` thay vì số vô lý như "61 ngày").
- **Cảnh báo pin yếu không trùng PowerDevil**:
  - Đã kiểm chứng `org_kde_powerdevil` đang chiếm tên D-Bus `org.kde.Solid.PowerManagement` trên session bus và tự bắn KNotification qua `/usr/share/knotifications6/powerdevil.notifyrc` (ngưỡng mặc định UPower 20% / 5%).
  - Thiết kế 2 lớp:
    1. **Trong giao diện DeckPanel (`deckpanel-ui`)**: luôn hiển thị dải cảnh báo màu vàng (`<= 20%` đang xả) / đỏ (`<= 10%` đang xả) trên thanh trạng thái khi bảng đang mở (không tạo toast hệ thống nên **không bao giờ trùng PowerDevil**).
    2. **Thông báo hệ thống nền (`deckpanel-agent`, user, sự kiện UPower, không poll)**: kiểm tra `NameHasOwner` trên session bus cho `org.kde.Solid.PowerManagement`, `org.gnome.SettingsDaemon.Power`, `org.xfce.PowerManager`.
       - Nếu **có** bất kỳ dịch vụ nào đang chạy (như KDE PowerDevil) ⇒ **tắt hoàn toàn** việc gửi `org.freedesktop.Notifications.Notify`.
       - Chỉ khi **không có** DE power manager (VD: Sway/Hyprland tối giản sau này) ⇒ gửi tối đa 1 thông báo ở mốc `<= 20%` và 1 thông báo khẩn ở mốc `<= 10%`, có trễ hồi (chỉ kích hoạt lại sau khi sạc vượt `25%`/`15%` hoặc cắm rồi rút sạc).
- **Trường hợp lỗi & test**:
  - Máy không có pin (desktop) ⇒ ẩn thời gian pin và cảnh báo.
  - Test: kiểm chứng bộ lọc `battery_time_secs` (loại `0`, `< 60s`, `> 48h`, `power_now < 0.5W`), định dạng `Xg Yp`, logic trễ hồi cảnh báo pin yếu, và ức chế thông báo khi giả lập `PowerDevil` đang tồn tại.

---

## (b) Rủi ro phần cứng & các chốt chặn bắt buộc

| Rủi ro | Nguyên nhân tiềm ẩn | Chốt chặn thiết kế bắt buộc |
|---|---|---|
| **Quá nhiệt APU / cháy nhiệt** | Người dùng đặt quạt 0% lúc nóng; đổi `platform_profile` làm EC tắt custom curve; chỉ chỉnh `pwm1` mà bỏ `pwm2`; gỡ/dừng daemon khi đang giữ curve thấp. | 1. Sàn an toàn cứng trong `deckpanel-core` (`>=70°C→30%`, `>=80°C→55%`, `>=90°C→80%`, `>=95°C→100%`, đơn điệu tăng) áp trước cả lưu lẫn ghi.<br>2. Ghi đồng bộ mọi kênh `pwm*` (`pwm1` + `pwm2`), ghi đủ 8 điểm rồi mới ghi `pwm*_enable = 1`.<br>3. Ghi lỗi ⇒ fallback `pwm*_enable = 3` (hoặc `2`).<br>4. Áp lại sau đổi profile (cả nội bộ lẫn tín hiệu PPD) và resume.<br>5. `Service::shutdown()` trả quạt về Auto (`3`/`2`). |
| **Treo GPU / kẹt xung SMU** | Ghi `pp_od_clk_voltage` khi chưa ở `manual`; ghi xung ngoài `OD_RANGE`; bỏ dở `s 0`/`s 1` không `c`; ghi ngay sau resume khi SMU chưa sẵn sàng; spam commit khi kéo slider. | 1. Luôn đọc live `OD_RANGE` và clamp cứng `[min, max]`; cấm ghi lệnh điện áp (`v`) hoặc VRAM (`m`).<br>2. Bắt buộc thứ tự `manual` → `s 0` → `s 1` → `c`; lỗi bất kỳ bước nào lập tức rollback `r` → `c` → `auto`.<br>3. Khi mở khoá luôn ghi `r` → `c` trước `auto`.<br>4. Chờ `RESUME_SETTLE = 1500ms`, lỗi sau resume chỉ rollback `auto`, không retry lặp.<br>5. Debounce 500ms trên UI; `shutdown()` trả `auto`. |
| **Màn đen / mất hiển thị** | Ép chế độ ngoài EDID hoặc áp 120 Hz lên màn hình phụ 60 Hz (`DP-2`); bấm liên tiếp làm kẹt modeset KWin. | 1. Chỉ chọn `mode_id` có sẵn khớp đúng `WxH` hiện tại từ `kscreen-doctor -o`, không tạo custom mode.<br>2. Mặc định chỉ thao tác trên panel tích hợp `eDP-*`, chỉ bật nút tần số tồn tại trên output đó.<br>3. Khoá trùng thao tác 1.5s + timeout 2s.<br>4. Fake backend tự bật khi `--session-bus` hoặc `--sysfs-root != /sys`. |
| **Xung đột daemon & nhấp nháy nguồn** | `steamos-manager` (khi Steam gọi) hoặc `power-profiles-daemon` đổi trạng thái ngoài ý muốn; sạc USB-C PD nhấp nháy lúc cắm. | 1. `Get*State` luôn đọc sysfs thật, không trả cache cũ.<br>2. Debounce 500ms cho sự kiện AC từ UPower.<br>3. Đổi profile luôn đi qua `power-profiles-daemon` khi nó chạy.<br>4. Ghi `config.toml` atomic (`tmp + fsync + rename`). |

---

## (c) Chia gói tuần tự cho DeepSeek triển khai

Mỗi gói tự `cargo build` + `cargo test` sạch, không phá gói trước, không đụng máy thật trong test.

| Gói | Phụ thuộc | Phạm vi & File chính | Tiêu chí xong (build/test) |
|---|---|---|---|
| **G1: Khôi phục đầy đủ & UI 3 tab (LB/RB)** | — | • `crates/deckpanel-core/src/lib.rs`: thêm `#[serde(default)]` `last_watts`, `last_profile`, `charge_limit` vào `Config`.<br>• `crates/deckpaneld/src/{service.rs, main.rs, signals.rs}`: lưu các giá trị chỉnh tay + `charge_limit`, đổi `restore_active` → `restore_all`.<br>• `crates/deckpanel-ui/src/{input.rs, state.rs, ui.rs}`: thêm `ui_l1`/`ui_r1` → `PrevTab`/`NextTab`, tổ chức 3 tab (`Nhanh` / `Hiệu năng` / `Hệ thống`) + thanh tóm tắt 1 dòng. | `cargo test` pass; đọc được `config.toml` cũ không lỗi; `restore_all` khôi phục cả TDP tay & `charge_limit`; chuyển tab bằng `ui_l1`/`ui_r1`, phím và chạm. |
| **G2: Đường cong quạt (`asus_custom_fan_curve`)** | G1 | • `crates/deckpanel-core/src/lib.rs` (hoặc `fan.rs`): `FanMode`, `FanConfig`, `enforce_fan_safety`, đọc/ghi `asus_custom_fan_curve` (`pwm1`+`pwm2`).<br>• `crates/deckpanel-ipc/src/lib.rs`: `FanStateDto`, `GetFanState`, `SetFanMode`, `SetCustomFanCurve`.<br>• `crates/deckpaneld/src/{daemon.rs, service.rs, signals.rs}`: áp quạt + áp lại khi đổi profile / tín hiệu PPD `ActiveProfile` / resume + trả Auto khi `shutdown()`.<br>• `crates/deckpanelctl/src/main.rs`: lệnh `fan`.<br>• `crates/deckpanel-ui/src/{io.rs, message.rs, state.rs, ui.rs}`: mục Quạt & trình sửa 8 điểm ở tab `Hiệu năng`. | Test sysfs giả kiểm tra thứ tự ghi điểm → `pwm*_enable=1`, sàn an toàn nhiệt, fallback `3`/`2` khi lỗi và khi `shutdown()`, áp lại sau đổi profile; UI test chỉnh 8 điểm bằng tay cầm và cảm ứng. |
| **G3: Tự đổi preset khi cắm/rút sạc** | G1, G2 | • `crates/deckpanel-core/src/lib.rs`: `AcPolicyConfig`, `Sysfs::on_ac()`, dọn tham chiếu khi `Config::remove`.<br>• `crates/deckpanel-ipc/src/lib.rs`: `AcPolicyDto`, `GetAcPolicy`, `SetAcPolicy`.<br>• `crates/deckpaneld/src/{daemon.rs, service.rs, signals.rs, main.rs}`: watcher UPower `OnBattery` + debounce 500ms, `on_power_source_changed`, tích hợp `restore_all`.<br>• `crates/deckpanelctl/src/main.rs`: lệnh `ac`.<br>• `crates/deckpanel-ui/src/{io.rs, message.rs, state.rs, ui.rs}`: cài đặt AC/Pin ở tab `Hệ thống`. | Test giả lập cắm/rút sạc áp đúng preset (kèm quạt từ G2), bỏ qua khi preset đích rỗng hoặc đã xoá, khôi phục đúng preset nguồn hiện tại sau resume. |
| **G4: CPU Boost & Khoá xung GPU** | G1 | • `crates/deckpanel-core/src/lib.rs` (hoặc `tuning.rs`): `CpuBoost` (`cpufreq/boost` + fallback `no_turbo`), tìm `drm/card*`, parse `OD_RANGE`, khoá/mở `pp_od_clk_voltage` có rollback.<br>• `crates/deckpanel-ipc/src/lib.rs`: `TuningStateDto`, `GetTuningState`, `SetCpuBoost`, `SetGpuClock`.<br>• `crates/deckpaneld/src/{daemon.rs, service.rs}`: lưu `config.toml`, áp khi boot/resume (có rollback), trả GPU về `auto` khi `shutdown()`.<br>• `crates/deckpanelctl/src/main.rs`: lệnh `cpu-boost`, `gpu-clock`.<br>• `crates/deckpanel-ui/src/{io.rs, message.rs, state.rs, ui.rs}`: toggle Boost & slider GPU ở tab `Hiệu năng`. | Test sysfs giả trên `card1` kiểm chứng `manual→s 0→s 1→c`, clamp `OD_RANGE`, rollback `r→c→auto` khi ghi lỗi, mở khoá `r→c→auto`, `shutdown()` trả `auto`. |
| **G5: Đầu ra âm thanh & Tắt/bật micro** | G1 | • `crates/deckpanel-ui/src/quick/{mod.rs, system.rs, fake.rs, worker.rs, test.rs}`: parse `wpctl status` (chỉ khối `Audio/Sinks`), `wpctl set-default`, mic `@DEFAULT_AUDIO_SOURCE@`, mở rộng `pactl subscribe` thêm `source`.<br>• `crates/deckpanel-ui/src/{state.rs, ui.rs}`: hàng Đầu ra âm thanh & Micro ở tab `Nhanh`. | Test parser trên mẫu `wpctl status` thật (bỏ qua `Video/Sinks`), test `FakeBackend` + `Worker` không gọi `wpctl` thật. |
| **G6: 60/120 Hz, VRR, Bàn phím ảo & Chụp màn hình** | G1 | • Tạo `crates/deckpanel-ui/src/display.rs` (`DisplayBackend`, `KScreenBackend`, `FakeDisplayBackend`) và `crates/deckpanel-ui/src/desktop.rs` (`DesktopActions`, `KdeDesktopActions`, `FakeDesktopActions`).<br>• Cập nhật `crates/deckpanel-ui/src/quick/{mod.rs, worker.rs, system.rs, fake.rs}` (tích hợp `DisplayBackend`), `runtime.rs`, `main.rs` (`PostCloseAction` chạy sau khi surface đóng + settle 50/150ms), `state.rs`, `ui.rs` (tab `Nhanh`). | Test parser `kscreen-doctor -o` giữ nguyên độ phân giải `1600x900` khi đổi 60↔120 Hz, xử lý `Vrr: incapable`; test `PostCloseAction` chạy sau khi đóng bảng bằng fake backend. |
| **G7: Thời gian pin còn lại & Cảnh báo pin yếu** | G1 | • `crates/deckpanel-core/src/lib.rs`: mở rộng `Telemetry` (`battery_status`, `battery_time_secs`) + hàm lọc giá trị ảo (`60s..=48h`, `>=0.5W`).<br>• `crates/deckpanel-ui/src/{io.rs, state.rs, ui.rs}`: theo dõi UPower `DisplayDevice` (fallback sysfs), hiển thị thời gian pin + banner pin yếu trong bảng.<br>• `crates/deckpanel-agent/src/main.rs`: theo dõi UPower, chỉ gửi `org.freedesktop.Notifications` khi không có PowerDevil/GNOME/Xfce PowerManager (kèm trễ hồi). | Test bộ lọc loại `5332560s` / `0.015W`, test định dạng giờ/phút, test trễ hồi cảnh báo & test ức chế thông báo khi PowerDevil tồn tại. |
