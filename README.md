# DeckPanel

**A native, Armoury Crate–style quick settings overlay for the ASUS ROG Ally on Linux, written in Rust.**

[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](https://www.rust-lang.org/)
[![Wayland](https://img.shields.io/badge/Wayland-wlr--layer--shell-blue.svg)](https://wayland.app/protocols/wlr-layer-shell-unstable-v1)
[![UI](https://img.shields.io/badge/UI-Iced%200.14%20%2B%20Optical%20Liquid%20Glass-white.svg)](https://iced.rs/)
[![Arch Linux](https://img.shields.io/badge/Arch%20Linux-PKGBUILD%20included-1793d1.svg)](packaging/arch/PKGBUILD)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)

DeckPanel is a fast, floating overlay panel designed for handheld gaming on Linux desktops (KDE Plasma / SteamOS Desktop Mode and other Wayland compositors). **Short-press** the ROG Ally **Armoury Crate** button at any time to adjust power limits, fan curves, controller mode, display settings, RGB rings, and firmware toggles—by **gamepad, touch, or keyboard**—without leaving your game. **Long-press** Armoury Crate to toggle the companion **[GlassKey](https://github.com/trihieuvo/GlassKey)** virtual keyboard overlay open or closed.

<p align="center">
  <img src="docs/screenshots/deckpanel-quick.png" alt="DeckPanel Optical Liquid Glass UI on ROG Ally" width="520" />
</p>

---

## Highlights

- **Pure Achromatic Optical Liquid Glass UI**
  - Detached floating navigation rail + main glass blade with concentric radii. Cards and buttons are clear glass; the gamepad cursor is a ringed highlight that glides from card to button. Without the GPU backend, focus is shown by dimming unfocused cards and highlighting the focused one.
  - **Portable across DEs, WMs, and VMs:** Uses standard Wayland protocols (`wlr-layer-shell` + `ext_background_effect_manager_v1` background blur) and 2D vector canvas rendering (`wgpu` GPU first, with automatic `tiny-skia` CPU fallback and high-contrast obsidian glass tint when compositor blur is unavailable). Automatically falls back to a standard floating window on GNOME, X11, or VMs.
- **Ergonomic 6-Tab Layout & Unified Controls**
  - **Quick:** 3-mode Controller switcher (`Xbox 360` / `Mouse + KB` / `Steam Deck`), Quick Actions (`Steam FPS (F10)` / `Virtual Keyboard` / `Screenshot`), Brightness, Volume (+ Mute), Wi-Fi, Bluetooth.
  - **Perf:** Power Presets (locked `Silent 10W`, `Performance 15W`, `Turbo 25W` + **Auto-Save** on `Custom` & user presets), TDP (`SPL / SPPT / FPPT`), Power Profile, CPU Boost, GPU Clock Lock, 8-point safety-enforced Fan Curve editor, Add/Delete custom presets, and Restore Defaults.
  - **Media:** Refresh Rate (`60 / 120 Hz`), VRR, built-in eDP Display Rotation (with 10-second confirmation & auto-revert), Panel Display target, Audio Output selector, Microphone mute.
  - **RGB:** Direct `hidraw` joystick RGB ring control (`Static`, `Breathing`, `Rainbow`, and `Battery %` live indicator with 4 configurable color thresholds), preset colors, brightness.
  - **Power:** Sleep / Reboot / Power Off (with double confirmation and `systemd` inhibitor awareness), Battery Charge Limit slider (`40–100%`), AC/Battery automatic preset switching (applied immediately, with retry and reconcile).
  - **System:** ASUS firmware toggles (`Boot sound`, `MCU power save`) and live hardware telemetry (`Power`, `Temp`, `Battery`, `Dual Fan RPM`).
- **Handheld-First Navigation**
  - Unified `← / →` immediate switching on non-destructive settings, `LB / RB` tab switching, smooth inertial touch scrolling with slider touch-guard, and a dynamic context-aware footer showing exact controls for the focused card.
- **Privilege Separation & Hardware Safety**
  - Only `deckpaneld` runs as root, validating every D-Bus request via **Polkit** and strict parameter clamping.
  - Custom fan curves enforce monotonic temperature ordering and hardware safety floors (`>= 10%` everywhere, escalating floors at high temperatures) so the APU can never be silently suffocated.
- **Multilingual (i18n)**
  - English by default (independent of system locale), with full Vietnamese support via `--lang en|vi` or `DECKPANEL_LANG`.

---

## Feature Details

### 3-Mode Controller Switching (`InputPlumber`)
On KDE Desktop with Steam running in the background, Steam normally claims InputPlumber's default `deck-uhid` controller and turns it into desktop mouse/keyboard controls (`desktop_neptune.vdf`). DeckPanel solves this cleanly with three modes:

| Mode | InputPlumber Target | Behavior |
|---|---|---|
| **Xbox 360** (`gamepad`) | `xb360` + `default.yaml` | True native gamepad (`/dev/input/js*`); Steam loads `empty.vdf` so desktop games and emulators get real controller input without mouse hijacking. |
| **Mouse + KB** (`mouse`) | Custom `mouse-keyboard.yaml` | Desktop pointer/WASD profile that keeps `ui_*` events intact so the Armoury Crate button still opens and navigates DeckPanel. Automatically restores gamepad mode on agent disconnect, suspend, or restart. |
| **Steam Deck** (`deck`) | `deck-uhid` | Full Steam Deck emulation when you need gyro, back paddles, or Steam Input layouts. |

### Locked Built-in Presets & Auto-Save Custom Presets
- Built-in presets (`Silent 10W`, `Performance 15W`, `Turbo 25W`) are locked both in the UI and in `deckpaneld` so they cannot be overwritten or deleted accidentally.
- Selecting **`Custom`** (or adding up to 8 presets) unlocks TDP (`SPL / SPPT / FPPT`) and Power Profile editing—changes **auto-save** automatically once the debounce settles or when closing the panel.
- **Restore default presets** (2-tap confirmation, or `deckpanelctl preset reset`) restores the 4 default presets while preserving any extra custom presets you created.

### Armoury Crate Long-Press Virtual Keyboard (`GlassKey`)
`deckpaneld` derives a non-destructive InputPlumber profile (`/var/lib/deckpanel/inputplumber-gamepad.yaml`) that preserves your active gamepad target (`xb360` or `deck-uhid`) while remapping the ROG Ally firmware's hardware long-press (`QuickAccess2`) to `dbus: ui_osk`.
- **Short-press Armoury Crate (`QuickAccess`):** opens/closes **DeckPanel** immediately with zero hold delay.
- **Long-press Armoury Crate (`QuickAccess2`):** handled by `deckpanel-agent` to toggle **[GlassKey](https://github.com/trihieuvo/GlassKey)** (`io.github.glasskey.UI1` / `glasskey-ui --toggle`), falling back automatically to KDE's `org.kde.kwin.VirtualKeyboard` if GlassKey is not installed. The **Quick → Keyboard** button uses the same priority chain.

### Steam FPS Overlay Toggle (`F10`)
Instead of modifying game configs or requiring MangoHud, `deckpaneld` exposes a persistent virtual keyboard (`/dev/uinput`) restricted strictly to allowed keys (`f10`, Polkit-gated). Pressing **FPS (F10)** closes DeckPanel, waits 150 ms for the compositor to restore focus to your game, and taps `F10` to toggle Steam's built-in performance overlay.

### Direct HIDRAW Joystick RGB Rings
`deckpaneld` writes ASUS Aura packets (`0b05:1abe`, report `0x5A`) directly to `/dev/hidraw*` rather than kernel LED sysfs (which clamps channels and fails to illuminate rings on ROG Ally). Supports `Static`, `Breathing`, `Rainbow`, and `Battery %` with four configurable bands (defaults: Green `≥ 75%`, Blue `50–74%`, Yellow `25–49%`, Red `< 25%`), refreshed every 10 seconds.


### Optical Liquid Glass Shader (`wgpu` WGSL)

On the GPU (`wgpu`) layer-shell backend every glass surface is painted by one fragment shader ([`crates/deckpanel-ui/src/glass.rs`](crates/deckpanel-ui/src/glass.rs)), with optics adapted from the MIT-licensed [bilalgursen/liquid-glass](https://github.com/bilalgursen/liquid-glass). `glass.rs`, `surface.rs` and `backdrop.rs` are identical in GlassKey and DeckPanel.

- **Clear but readable:** instead of laying a milky tint over the backdrop, each material remaps its brightness into a narrow range and keeps (boosts) its colour. The tone follows what is behind: bright wallpaper gives light glass with dark ink, dark wallpaper gives dark glass with white ink.
- **Edge optics:** rounded bezel refraction with a little dispersion, a rim lit from the upper left, frost that sharpens towards the edge, and a soft shadow.
- **Press and focus motion:** cards, pills and rail tabs light up when pressed and stay lit while held; the gamepad cursor glides to the next target in about 0.15 s; pages dissolve in without moving; the panel slides in from the right edge once the picture behind it and the current settings are ready, and back out when closed ([`surface.rs`](crates/deckpanel-ui/src/surface.rs)). Frames are only drawn while something moves.
- **Real backdrop capture on KDE Plasma/KWin:** once per open, the screen hosting the overlay is captured through `org.kde.KWin.ScreenShot2` (async, off the UI thread; KWin hides the caller's own windows). The picture is not live: what changes behind an open overlay is not reflected.
- **Automatic fallback:** without capture (GNOME, X11, VMs, gamescope, `DECKPANEL_NO_CAPTURE=1`) the glass is a translucent tint over the compositor's blur. On CPU `tiny-skia` the plain Iced theme is used.
- Tuning: `GLASS_TONE=light|dark` forces the tone; `GLASS_SLOWMO=8` slows every glass animation down 8×; `GLASS_MOTION=0|1` turns motion off or on (by default it is off when Plasma's animation speed is set to instant).

---

## Architecture

DeckPanel is organized as a 6-crate Rust workspace:

| Crate | Binary / Role | Privilege |
|---|---|---|
| `crates/deckpanel-core` | Hardware abstraction (`sysfs`, `hwmon`, `asus-armoury`, `hidraw` RGB, fan safety floor enforcement, config persistence). | Library |
| `crates/deckpanel-ipc` | Shared D-Bus interface definitions (`io.github.deckpanel.Daemon1`) and DTOs via `zbus`. | Library |
| `crates/deckpaneld` | System daemon managing `/sys`, `/var/lib/deckpanel/config.toml`, InputPlumber mode switching, Polkit authorization, and `/dev/uinput` key injection. | `root` (systemd system service) |
| `crates/deckpanel-agent` | User background agent listening for the Armoury Crate quick-access button and monitoring UPower low-battery alerts. | User (systemd user service) |
| `crates/deckpanel-ui` | Floating overlay UI (`iced 0.14` + `layershellev` + `wgpu`/`tiny-skia`), audio/display/radio/screenshot helpers. | User |
| `crates/deckpanelctl` | Full-featured CLI client and read-only `doctor` health diagnostic tool. | User |

---

## Resource Footprint

Measured directly on an ASUS ROG Ally (1280×720, KDE Plasma 6 Wayland, AMD RADV Vulkan, `deckpanel 0.1.0-10`):

| State / Process | Resident RAM (RSS) | Private RAM (`Private_Dirty`) | Idle CPU | Notes |
|---|---:|---:|---:|---|
| **`deckpaneld`** *(background)* | ~4.6 MB | ~2.7 MB | 0.0% | ~1.3 s total CPU time over 1+ hour |
| **`deckpanel-agent`** *(background)* | ~3.7 MB | ~0.7 MB | 0.0% | Listens for the Armoury Crate button |
| **`deckpanel-ui`** *(overlay closed)* | **0 MB** | **0 MB** | **0.0%** | Process exits completely when closed |
| **`deckpanel-ui`** *(overlay open, GPU)* | ~81.6 MB | **~16.5 MB** | ~0.33% *(1 core)* | ~39.3 MB of RSS/PSS is shared AMD Mesa/Vulkan/LLVM libraries already loaded by games and KWin |

- **While gaming (panel closed):** total footprint is **~8.3 MB RSS and 0% CPU**.
- **While open over a game:** net incremental RAM is **~25–30 MB** (since `libLLVM`, `libvulkan_radeon`, and `libgallium` are shared with the compositor/game), and drops immediately back to **0 MB** on close.
- **Note on `systemctl --user status deckpanel-agent`:** systemd's cgroup `Memory` figure includes reclaimable Linux file page cache from shared libraries loaded by child processes; actual private anonymous memory (`memory.stat` → `anon`) stays under **1 MB** while idle.

---

## Requirements

- **Hardware:** ASUS ROG Ally / ROG Ally X running Linux with `asus-armoury` firmware-attributes kernel support (6.12+ / Bazzite / CachyOS / SteamOS / Arch Linux kernels).
- **Core runtime:** `wayland`, `libxkbcommon`, `systemd`, `polkit`, `dbus`.
- **Optional (gracefully degraded if absent):**
  - `vulkan-icd-loader` + `vulkan-radeon` (or `mesa`) — GPU rendering (`wgpu`) for true transparency, drop shadows, and compositor blur (falls back automatically to CPU `tiny-skia`).
  - `inputplumber` — Armoury Crate trigger button, gamepad navigation, and controller mode switching.
  - `power-profiles-daemon` — Platform profile switching (`Quiet` / `Balanced` / `Performance`).
  - `wireplumber` + `libpulse` — Volume, mute, mic, and audio output switching.
  - `kscreen` (`kscreen-doctor`) — Display refresh rate, VRR, and eDP rotation on KDE Plasma.
  - `upower` — Battery remaining-time estimates and low-battery alerts.
  - [`glasskey`](https://github.com/trihieuvo/GlassKey) — Companion Optical Liquid Glass virtual keyboard toggled by long-pressing Armoury Crate or tapping Quick → Keyboard.
  - `spectacle` — Screenshot quick action.

---

## Installation

### Arch Linux / SteamOS / CachyOS (`PKGBUILD`)

Build and install locally using the included Arch package definition (uses `--locked`, no network crate fetch during package build):

```bash
git clone https://github.com/trihieuvo/DeckPanel.git
cd DeckPanel/packaging/arch
makepkg -f
sudo pacman -U deckpanel-*.pkg.tar.zst
```

The package automatically installs binaries to `/usr/bin`, systemd units to `/usr/lib/systemd/{system,user}`, D-Bus and Polkit policies, and enables `deckpaneld.service` + `deckpanel-agent.service`.

**Verify your installation:**

```bash
deckpanelctl doctor
```

**Uninstall** (preserves `/var/lib/deckpanel` presets and curves):

```bash
sudo pacman -Rns deckpanel
# Optional: remove saved configuration completely
sudo rm -rf /var/lib/deckpanel
```

### From Source (`install.sh`)

```bash
cargo build --release --locked
sudo packaging/install.sh
```

To uninstall without deleting saved presets:

```bash
sudo packaging/install.sh --uninstall
```

> **Note:** If migrating from `install.sh` to the Arch package, run `sudo packaging/install.sh --uninstall` first to avoid duplicate services in `/usr/local/bin` and `/usr/bin`.

---

## Usage

### Launching the Overlay

Press the **Armoury Crate** button (handled by `deckpanel-agent`), or launch manually:

```bash
deckpanel-ui [--backend auto|layer-shell|floating] [--lang en|vi]
```

- `--backend auto` *(default)*: uses `wlr-layer-shell` on Wayland compositors (except GNOME, which uses floating window mode) and floating window mode on X11/VMs.
- `--lang en|vi`: overrides `DECKPANEL_LANG` (defaults to `en`).

### Gamepad & Keyboard Controls

| Input | Action |
|---|---|
| `LB` / `RB` | Switch tabs (`Quick` / `Perf` / `Media` / `RGB` / `Power` / `System`) |
| `↑` / `↓` | Move focus between cards |
| `←` / `→` | Adjust sliders or switch options immediately (hold to keep moving a slider) |
| `A` / `Enter` | Toggle switch, expand TDP (`SPL/SPPT/FPPT`), edit fan point, or confirm destructive action |
| `B` / `Esc` | Exit fan-point editing / cancel confirmation / close overlay |

### CLI Reference (`deckpanelctl`)

```bash
# Diagnostics & status (read-only, no sudo required)
deckpanelctl doctor
deckpanelctl status

# Power & presets
deckpanelctl tdp 18
deckpanelctl limits 15 20 25
deckpanelctl profile balanced
deckpanelctl preset list
deckpanelctl preset apply Performance
deckpanelctl preset save "Indie 12W" 12 15 18 low-power
deckpanelctl preset delete "Indie 12W"
deckpanelctl preset reset

# Tuning & fan curves
deckpanelctl cpu-boost off
deckpanelctl gpu-clock 1600          # or: auto
deckpanelctl fan quiet               # auto | quiet | cool | custom
deckpanelctl fan curve 15 20 30 40 55 70 85 100

# Controller, Steam FPS, RGB & firmware
deckpanelctl input-mode gamepad      # gamepad (Xbox 360) | mouse | deck
deckpanelctl send-key f10
deckpanelctl rgb on
deckpanelctl rgb effect battery      # static | breathing | rainbow | battery
deckpanelctl rgb color white         # named color or RRGGBB hex
deckpanelctl rgb brightness 60
deckpanelctl rgb levels 75 50 25     # battery bands: green/blue/yellow thresholds
deckpanelctl firmware boot-sound off
deckpanelctl firmware mcu-powersave on

# Battery & AC policy
deckpanelctl charge 80               # 40-100 (slider in UI)
deckpanelctl ac on Turbo Custom      # auto-switch preset on AC / Battery
```

---

## Development & Testing

```bash
# Run full workspace unit test suite (333 tests)
cargo test --workspace

# Strict Clippy lint check across all targets
cargo clippy --workspace --all-targets -- -D warnings

# Run UI against a mock sysfs / session D-Bus without touching real hardware
deckpanel-ui --backend floating --session-bus --sysfs-root /path/to/mock-sysfs
```

Additional design notes and planning history are available in [`docs/`](docs/).

---

## License

DeckPanel is licensed under the [MIT License](LICENSE).
