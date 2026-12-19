# Bản nháp thiết kế lại DeckPanel

Ba hướng thiết kế giao diện nổi (floating) cho **ROG Ally (1280×720 logic, 7 inch cảm ứng + tay cầm, KDE Plasma Wayland)**, kết hợp **Material 3 Expressive** (màu theo seed, bo góc lớn, switch/slider to ≥44px, chuyển động lò xo) và **Apple Liquid Glass** (kính mờ, viền bắt sáng, chiều sâu phân lớp).

Tất cả 3 file đều tự chứa (HTML/CSS/JS thuần, không CDN/ảnh ngoài) và đủ toàn bộ điều khiển hiện có trong `state.rs` & `ui.rs`.

## Cách dùng thử bản nháp

Mở trực tiếp `a.html`, `b.html`, hoặc `c.html` trên trình duyệt:

- **Tay cầm giả lập**: `↑` `↓` chọn mục · `←` `→` chỉnh giá trị · `Enter` = nút `A` · `Q` / `E` = `LB` / `RB` đổi tab · `Esc` = `B` (thoát chỉnh mốc quạt / huỷ xác nhận nguồn / đóng bảng).
- **Thanh công cụ phía trên khung 1280×720**: đổi **màu chủ đạo (Material You seed)**, chuyển **Dark / Light Glass**, và bật **`+40% Text Test`** để kiểm tra độ an toàn khi dịch sang ngôn ngữ dài hơn (~40%).

---

## So sánh 3 hướng thiết kế

### Hướng A — `a.html`: Floating Glass Blade (Cánh kính nổi bên phải + Thanh tab dọc tách rời)
- **Ý tưởng**: Giữ thói quen mở nhanh bên phải của máy cầm tay để **hơn 55% khung game bên trái vẫn nhìn rõ**, nhưng tách hoàn toàn khỏi mép màn hình (`margin 24px` các phía). Tách thành **2 khối kính song sinh**: thanh tab dọc gọn bên trái (`LB`/`RB`, nút Làm mới/Đóng, mini pin/watt) và khung điều khiển rộng 486px bên phải với slider dạng "Liquid Fill" kéo bằng ngón cái.
- **Ưu điểm**:
  - Thân thiện nhất khi chỉnh nhanh giữa trận game (không che giữa màn hình, dễ chạm ngón cái phải).
  - Thanh tab dọc tiết kiệm ~65px chiều cao cho nội dung cuộn.
  - Rất gần cấu trúc 1 cột của `ui.rs` hiện tại → dễ hiện thực nhất bằng `iced`, logic `focus_fraction()` giữ nguyên đơn giản.
- **Nhược điểm**:
  - Danh sách trong tab Quick và System vẫn cần cuộn nhiều hơn hướng B.
  - Chiều rộng thẻ hẹp hơn hướng B khi ngôn ngữ dịch quá dài (dù đã mở rộng từ 420px lên 486px và cho nút xuống hàng mềm).

### Hướng B — `b.html`: Centered Floating Command Sheet (Bảng nổi 2 cột giữa màn hình + Tab viên thuốc phía trên)
- **Ý tưởng**: Tận dụng tỉ lệ màn ngang 16:9 của ROG Ally. Bảng nổi cân đối giữa màn hình (`1040×648`, cách đều các mép), thanh tab dạng **Liquid Glass Segmented Pill** trượt mượt phía trên, nội dung chia **2 cột Bento** theo nhóm logic (ví dụ: Âm thanh & Màn hình | Mạng, Tay cầm & Công cụ).
- **Ưu điểm**:
  - Giảm cuộn xuống mức tối thiểu: gần như thấy toàn bộ điều khiển của mỗi tab trong 1–1.2 màn hình.
  - Không gian ngang rộng rãi, chịu được chuỗi dịch dài +40% rất thoải mái.
  - Cảm giác hiện đại, bề thế kiểu VisionOS / Control Center màn lớn.
- **Nhược điểm**:
  - Che phần lớn chính giữa màn hình game khi mở.
  - Điều hướng D-pad `↑↓` nhảy qua 2 cột cần đánh dấu focus thật nổi bật để mắt không bị lạc (dễ xử lý nhưng kém trực quan theo tuyến tính hơn 1 cột).

### Hướng C — `c.html`: Floating Islands & Split Inspector (3 đảo kính nổi + Bố cục Danh sách / Khung chỉnh lớn)
- **Ý tưởng**: Tách giao diện thành **3 đảo kính độc lập** lơ lửng: đảo Telemetry trên cùng, bảng chia đôi Master-Detail ở giữa (cột trái là danh sách gọn có sẵn công tắc nhanh, cột phải là **Focus Stage** phóng to mục đang chọn kèm hình trực quan: vòng LED joystick ROG Ally, đồ thị quạt 8 mốc có vùng an toàn nhiệt), và thanh tab nổi phía dưới kiểu Material 3 Floating Dock.
- **Ưu điểm**:
  - Mỗi điều khiển khi chỉnh có không gian cực lớn, ngón tay kéo cực dễ, thông tin không bao giờ bị rối.
  - Rất hợp với tay cầm: `↑↓` duyệt danh sách trái, `←→` chỉnh ngay trên khung lớn bên phải; có trực quan hoá vòng RGB và đường cong quạt rất đẹp.
  - Xử lý văn bản dài +40% tốt nhất vì mỗi mục có cả khung riêng bên phải.
- **Nhược điểm**:
  - Khi dùng cảm ứng cần thêm bước chạm để chọn mục (trừ các công tắc đã đặt trực tiếp bên trái).
  - Độ phức tạp layout và vẽ đồ thị/vòng RGB cao nhất trong 3 hướng khi viết bằng `iced`.

---

## Đề xuất

- **Đề xuất ưu tiên số 1: Hướng A (`a.html`)** nếu mục tiêu chính là **overlay chỉnh nhanh trong lúc chơi game** — không che tâm màn hình, ngón cái chạm tự nhiên, chuyển đổi từ kiến trúc `iced` hiện tại nhanh và ít rủi ro nhất, vẫn đạt trọn cảm giác bảng nổi + Material 3 Expressive + kính mờ.
- **Đề xuất thay thế mạnh mẽ: Hướng C (`c.html`)** nếu muốn DeckPanel mang cảm giác **"OS cầm tay thế hệ mới"** thật sự khác biệt, tối ưu tối đa cho điều khiển bằng tay cầm (D-pad trái / chỉnh lớn phải) và sẵn sàng đầu tư thêm widget `Canvas` nhẹ cho đồ thị quạt & mô phỏng vòng RGB.

---

## Ràng buộc hiện thực trên Rust `iced 0.14` + `iced_layershell` + `tiny-skia` (CPU)

Vì `iced` vẽ bằng CPU (`tiny-skia`) và không tự đọc framebuffer phía sau cửa sổ Wayland, dưới đây là phân loại hiệu ứng khi đưa vào sản phẩm thật (ưu tiên nhẹ pin):

| Hiệu ứng trong bản nháp | Khả năng trên `iced 0.14` + `tiny-skia` | Cách hiện thực / Xấp xỉ khuyến nghị |
|---|---|---|
| **Bảng nổi cách đều mép, bo góc lớn, bóng đổ** | **Làm thật 100%** | `LayerShellSettings { margin: (24, 24, 24, 24), anchor: ... }` (hoặc full transparent surface + căn giữa với hướng B/C), `Border::rounded(28..32)` và `Shadow` của `iced::widget::container`. |
| **Kính mờ thật (`backdrop-filter: blur`)** | **Cần KWin Wayland** | `iced` không tự blur được nền sau cửa sổ. Trên KDE Plasma Wayland có thể yêu cầu compositor làm mờ qua protocol `org_kde_kwin_blur_manager` (gắn blur region bo tròn khớp khung bảng từ `wl_surface`). **Fallback khi không có KWin blur**: nền bán trong suốt (`rgba` alpha `0.82–0.88`) + `Gradient::Linear` nhẹ + viền trên sáng 1px (`rgba(255,255,255,0.22)`). |
| **Viền bắt sáng kiểu Liquid Glass (specular rim)** | **Làm gần thật** | `iced` hỗ trợ `Border` 1 màu; để có cảm giác ánh sáng hắt từ cạnh trên, bọc 1 lớp `container` nền `Linear` gradient trắng mờ (`0.22 → 0.04`) với `padding(1)` bên ngoài khung chính. Rất rẻ trên CPU. |
| **Màu chủ đạo Material You (Dynamic Tonal)** | **Làm thật 100%** | Tính bảng token màu (accent, container, border, on-accent) từ 1 màu seed (có thể lấy từ accent KDE hoặc bảng chọn sẵn), áp dụng trực tiếp vào `Style` của widget. |
| **Switch to, Liquid Fill Slider, nút ≥44px, Focus nổi** | **Làm thật 100%** | Dùng custom style cho `toggler`, `slider`, `button`, hoặc widget tự vẽ nhẹ (hoặc `container` + `mouse_area` cho liquid slider). |
| **Mép cuộn mờ dần (scroll fade mask)** | **Xấp xỉ nhẹ** | `tiny-skia` không có alpha-mask lên `scrollable` có sẵn. Xấp xỉ bằng `stack!` đặt 2 dải gradient ngắn (14px) tiệp màu nền trên/dưới vùng cuộn (chỉ đẹp hoàn hảo khi nền đặc/bán trong cao; với nền kính trong suốt nên dùng padding thoáng + thanh cuộn mảnh thay vì dải che đục). |
| **Cuộn mượt quán tính & chuyển động lò xo (tab/focus)** | **Làm được (có kiểm soát pin)** | Dùng nội suy (spring / ease-out 180–260ms) kích hoạt bởi `window::frames()` **chỉ trong lúc đang chạy animation**, tắt ngay subscription khi đạt trạng thái đích. Tuyệt đối **không** chạy vòng lặp 60fps nền khi người dùng không thao tác để giữ CPU gần 0% và tiết kiệm pin tối đa. |
| **Đồ thị đường cong quạt 8 mốc & Vòng RGB (Hướng C)** | **Làm thật 100%** | Dùng `iced::widget::canvas` kèm `canvas::Cache` — chỉ vẽ lại khi người dùng đổi điểm quạt hoặc đổi màu RGB, gần như không tốn CPU. (Riêng hiệu ứng RGB cầu vồng/thở trên UI nên hiển thị tĩnh hoặc nhịp chậm khi đang mở đúng mục đó để tránh tốn pin). |
