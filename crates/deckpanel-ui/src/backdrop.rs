//! Optional real backdrop capture for optical refraction (`uBack`) via KWin's
//! ScreenShot2 D-Bus service (`CaptureActiveScreen`). On desktops without KWin
//! or when capture fails/disabled, the glass falls back to compositor-blur mode.
//!
//! ScreenShot2 writes raw Qt image bytes into a pipe we pass as a Unix FD.
//! KWin hides the caller's own windows during the capture (`hide-caller-windows`
//! defaults to true), so the overlay itself is never baked into the backdrop.

use std::{
    collections::HashMap,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, AtomicU64, Ordering}},
    task::{Context, Poll},
};

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures_util::Stream;
use zbus::OwnedVariant;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static OUTPUT_NAME: Mutex<Option<String>> = Mutex::new(None);

/// Name of the output the layer surface was placed on (e.g. `eDP-1`). Without
/// it the capture shows the *active* screen, which on a multi-monitor setup is
/// often not the one the overlay sits on.
pub fn set_output_name(name: &str) {
    if let Ok(mut slot) = OUTPUT_NAME.lock() {
        *slot = Some(name.to_owned());
    }
}

/// Which edge/region of the output the layer surface occupies.
/// KWin's screenshot API works in output coordinates; our layer surfaces span
/// the full width (GlassKey, bottom strip) or full height (DeckPanel, right strip).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceAnchor {
    /// Full output width, docked to the bottom edge.
    BottomFullWidth,
    /// Full output height, docked to the right edge.
    RightFullHeight,
}

/// Captured backdrop, already cropped to the layer surface and RGBA8 (sRGB).
/// `mip_levels[0]` is level 0; further levels are downsampled *and blurred*
/// copies, so the shader gets a smooth frost from a single trilinear fetch.
#[derive(Debug, Clone)]
pub struct BackdropImage {
    pub id: u64,
    pub width: u32,
    #[allow(dead_code)]
    pub height: u32,
    pub mip_levels: Vec<Vec<u8>>,
    pub mip_dims: Vec<(u32, u32)>,
    /// Mean sRGB luma of the region behind the surface, 0..=1.
    pub mean_luma: f32,
}

impl BackdropImage {
    fn new(levels: Vec<Vec<u8>>, dims: Vec<(u32, u32)>) -> Self {
        let mean_luma = levels.first().map_or(0.0, |base| {
            let (mut sum, mut count) = (0.0f64, 0u64);
            for px in base.as_chunks::<4>().0.iter().step_by(31) {
                sum += 0.2126 * f64::from(px[0])
                    + 0.7152 * f64::from(px[1])
                    + 0.0722 * f64::from(px[2]);
                count += 1;
            }
            (sum / count.max(1) as f64 / 255.0) as f32
        });
        Self {
            mean_luma,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            width: dims.first().map(|d| d.0).unwrap_or(1),
            height: dims.first().map(|d| d.1).unwrap_or(1),
            mip_levels: levels,
            mip_dims: dims,
        }
    }
}

pub fn env_enabled(var: &str) -> bool {
    match std::env::var(var) {
        Ok(value) => {
            let trimmed = value.trim();
            !(trimmed == "0"
                || trimmed.eq_ignore_ascii_case("false")
                || trimmed.eq_ignore_ascii_case("off"))
        }
        Err(_) => true,
    }
}

static CAPTURE_TX: OnceLock<Mutex<Option<UnboundedSender<Arc<BackdropImage>>>>> = OnceLock::new();
static PENDING: OnceLock<Mutex<Vec<Arc<BackdropImage>>>> = OnceLock::new();

fn sender_slot() -> &'static Mutex<Option<UnboundedSender<Arc<BackdropImage>>>> {
    CAPTURE_TX.get_or_init(|| Mutex::new(None))
}

fn pending_slot() -> &'static Mutex<Vec<Arc<BackdropImage>>> {
    PENDING.get_or_init(|| Mutex::new(Vec::new()))
}

/// A screenshot taken ahead of time, see [`prefetch`].
static EARLY: Mutex<Option<std::thread::JoinHandle<Option<Shot>>>> = Mutex::new(None);
static UNAVAILABLE: AtomicBool = AtomicBool::new(false);

/// True once it is known that no picture will ever arrive.
pub fn unavailable() -> bool {
    UNAVAILABLE.load(Ordering::Relaxed)
}

/// Takes the screenshot now, while the window is still being set up, so that
/// [`spawn_surface_capture`] only has to crop it. Call after [`set_output_name`].
pub fn prefetch(enable_var: &str) {
    if env_enabled(enable_var)
        && let Ok(mut early) = EARLY.lock()
    {
        *early = Some(std::thread::spawn(|| zbus::block_on(capture_output())));
    }
}

/// Request a single backdrop capture on a background thread. The result is
/// delivered asynchronously through [`backdrop_stream`]; the UI never blocks
/// first paint on KWin's screenshot pipeline (which can wait for a frame).
pub fn spawn_surface_capture(
    surface_w: f32,
    surface_h: f32,
    anchor: SurfaceAnchor,
    enable_var: &str,
) {
    if !env_enabled(enable_var) || surface_w < 2.0 || surface_h < 2.0 {
        UNAVAILABLE.store(true, Ordering::Relaxed);
        return;
    }
    std::thread::spawn(move || {
        let early = EARLY.lock().ok().and_then(|mut early| early.take());
        let shot = early
            .and_then(|thread| thread.join().ok().flatten())
            .or_else(|| zbus::block_on(capture_output()));
        let Some(shot) = shot else {
            UNAVAILABLE.store(true, Ordering::Relaxed);
            return;
        };
        let image = Arc::new(shot.crop(surface_w, surface_h, anchor));
        let sent = sender_slot()
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
            .is_some_and(|tx| tx.unbounded_send(image.clone()).is_ok());
        if !sent && let Ok(mut pending) = pending_slot().lock() {
            pending.push(image);
        }
    });
}

/// Stream of completed backdrop captures; register once in Iced subscriptions.
pub fn backdrop_stream() -> BackdropStream {
    let (tx, rx) = unbounded();
    if let Ok(mut slot) = sender_slot().lock() {
        *slot = Some(tx.clone());
    }
    if let Ok(mut pending) = pending_slot().lock() {
        for image in pending.drain(..) {
            let _ = tx.unbounded_send(image);
        }
    }
    BackdropStream { rx }
}

pub struct BackdropStream {
    rx: UnboundedReceiver<Arc<BackdropImage>>,
}

impl Stream for BackdropStream {
    type Item = Arc<BackdropImage>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.rx).poll_next(cx)
    }
}

/// One output as KWin hands it over: tightly packed RGBA8 (sRGB).
struct Shot {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    /// Captured pixels per logical px.
    scale: f32,
}

impl Shot {
    /// Layer surfaces are docked to the bottom/right of the output (and may be
    /// inset by a panel strut), so the strip behind one is taken from the
    /// bottom-right corner.
    fn crop(&self, surface_w: f32, surface_h: f32, anchor: SurfaceAnchor) -> BackdropImage {
        let (x, y, w, h) = match anchor {
            SurfaceAnchor::BottomFullWidth | SurfaceAnchor::RightFullHeight => {
                let w = ((surface_w * self.scale).round() as u32).clamp(1, self.width);
                let h = ((surface_h * self.scale).round() as u32).clamp(1, self.height);
                (self.width - w, self.height - h, w, h)
            }
        };
        let mut cropped = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for row in y..y + h {
            let start = ((row * self.width + x) as usize) * 4;
            cropped.extend_from_slice(&self.rgba[start..start + (w as usize) * 4]);
        }
        build_mips(cropped, w, h)
    }
}

async fn capture_output() -> Option<Shot> {
    let (mut reader, writer) = std::io::pipe().ok()?;
    let read_thread = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        buf
    });

    let conn = zbus::Connection::session().await.ok()?;
    let fd = zbus::wire::Fd::Owned(writer.into());
    let options = HashMap::from([(
        "native-resolution".to_owned(),
        OwnedVariant::from(true),
    )]);
    let output = OUTPUT_NAME.lock().ok().and_then(|slot| slot.clone());
    // The bodies own our copy of the pipe's write end; dropping them lets the
    // reader thread see EOF once KWin's writer finishes.
    let reply = match output {
        Some(name) => {
            conn.call_method(
                Some("org.kde.KWin.ScreenShot2"),
                "/org/kde/KWin/ScreenShot2",
                Some("org.kde.KWin.ScreenShot2"),
                "CaptureScreen",
                &(name, options, fd),
            )
            .await
        }
        None => {
            conn.call_method(
                Some("org.kde.KWin.ScreenShot2"),
                "/org/kde/KWin/ScreenShot2",
                Some("org.kde.KWin.ScreenShot2"),
                "CaptureActiveScreen",
                &(options, fd),
            )
            .await
        }
    };
    let reply = reply.ok()?;
    let results: HashMap<String, OwnedVariant> = match reply.body().deserialize() {
        Ok(r) => r,
        Err(_) => return None,
    };
    let width = results.get("width").and_then(|v| u32::try_from(v).ok())?;
    let height = results.get("height").and_then(|v| u32::try_from(v).ok())?;
    let stride = results.get("stride").and_then(|v| u32::try_from(v).ok())?;
    let format = results
        .get("format")
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(16);
    if width == 0 || height == 0 || stride < width * 4 {
        return None;
    }

    let bytes = read_thread.join().ok()?;
    if bytes.len() < (stride as usize) * (height as usize) {
        return None;
    }

    // Convert screenshot rows to tightly packed RGBA8 (sRGB).
    let mut rgba = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for y in 0..height as usize {
        let row = &bytes[y * stride as usize..y * stride as usize + width as usize * 4];
        match format {
            // QImage::Format_RGBX8888 — byte-ordered R,G,B,X.
            16 => {
                for px in row.as_chunks::<4>().0 {
                    rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
            }
            // QImage::Format_RGBA8888(_Premultiplied) — byte-ordered R,G,B,A.
            17 | 18 => {
                for px in row.as_chunks::<4>().0 {
                    rgba.extend_from_slice(&[px[0], px[1], px[2], px[3]]);
                }
            }
            // QImage::Format_RGB32 / ARGB32(_Premultiplied) — memory B,G,R,A/x.
            4..=6 => {
                for px in row.as_chunks::<4>().0 {
                    rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                }
            }
            // Format_BGR888
            15 => {
                for px in row.as_chunks::<3>().0 {
                    rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                }
            }
            _ => return None,
        }
    }

    let scale = results
        .get("scale")
        .and_then(|v| f64::try_from(v).ok())
        .filter(|s| *s >= 0.5)
        .unwrap_or(1.0) as f32;
    Some(Shot { rgba, width, height, scale })
}

fn build_mips(mut level: Vec<u8>, mut width: u32, mut height: u32) -> BackdropImage {
    let mut levels = Vec::new();
    let mut dims = Vec::new();
    loop {
        levels.push(level);
        dims.push((width, height));
        if width <= 1 && height <= 1 {
            break;
        }
        let prev = levels.last().expect("just pushed");
        let nw = (width / 2).max(1);
        let nh = (height / 2).max(1);
        let mut next = vec![0u8; (nw as usize) * (nh as usize) * 4];
        let w_us = width as usize;
        let h_us = height as usize;
        for y in 0..nh as usize {
            let sy0 = ((y * h_us) / nh as usize).min(h_us.saturating_sub(1));
            let sy1 = (((y + 1) * h_us) / nh as usize).min(h_us).max(sy0 + 1);
            for x in 0..nw as usize {
                let sx0 = ((x * w_us) / nw as usize).min(w_us.saturating_sub(1));
                let sx1 = (((x + 1) * w_us) / nw as usize).min(w_us).max(sx0 + 1);
                let (mut r, mut g, mut b, mut a, mut count) = (0u32, 0u32, 0u32, 0u32, 0u32);
                for yy in sy0..sy1 {
                    let row = yy * w_us;
                    for xx in sx0..sx1 {
                        let o = (row + xx) * 4;
                        r += prev[o] as u32;
                        g += prev[o + 1] as u32;
                        b += prev[o + 2] as u32;
                        a += prev[o + 3] as u32;
                        count += 1;
                    }
                }
                let o = (y * nw as usize + x) * 4;
                let n = count.max(1);
                next[o] = (r / n) as u8;
                next[o + 1] = (g / n) as u8;
                next[o + 2] = (b / n) as u8;
                next[o + 3] = (a / n) as u8;
            }
        }
        level = soften(&next, nw as usize, nh as usize);
        width = nw;
        height = nh;
    }
    BackdropImage::new(levels, dims)
}

/// A 3×3 binomial blur, so upscaled mip levels read as frost instead of blocks.
fn soften(src: &[u8], width: usize, height: usize) -> Vec<u8> {
    let pass = |src: &[u8], dx: usize, dy: usize| {
        let mut out = vec![0u8; src.len()];
        for y in 0..height {
            for x in 0..width {
                let before = (y.saturating_sub(dy) * width + x.saturating_sub(dx)) * 4;
                let after = ((y + dy).min(height - 1) * width + (x + dx).min(width - 1)) * 4;
                let at = (y * width + x) * 4;
                for c in 0..4 {
                    let sum = u32::from(src[before + c])
                        + 2 * u32::from(src[at + c])
                        + u32::from(src[after + c]);
                    out[at + c] = ((sum + 2) / 4) as u8;
                }
            }
        }
        out
    };
    pass(&pass(src, 1, 0), 0, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mip_chain_halves_down_to_one_pixel() {
        let pixels = vec![200u8; 8 * 4 * 4];
        let image = build_mips(pixels, 8, 4);
        assert_eq!(image.width, 8);
        assert_eq!(image.height, 4);
        assert_eq!(image.mip_dims, vec![(8, 4), (4, 2), (2, 1), (1, 1)]);
        assert_eq!(image.mip_levels.len(), 4);
        assert_eq!(image.mip_levels[1].len(), 4 * 2 * 4);
        assert!(image.mip_levels.iter().all(|lvl| lvl.iter().all(|&b| b == 200)));
    }

    #[test]
    fn crop_takes_the_bottom_right_corner() {
        // 4×2 pixels at scale 2, each one's red channel its index.
        let rgba = (0..8u8).flat_map(|i| [i, 0, 0, 255]).collect();
        let shot = Shot { rgba, width: 4, height: 2, scale: 2.0 };
        let image = shot.crop(1.0, 0.5, SurfaceAnchor::RightFullHeight);
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(image.mip_levels[0], [6, 0, 0, 255, 7, 0, 0, 255]);
    }
}
