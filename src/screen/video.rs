//! From a captured picture to a VP8 one: colour conversion, scaling down
//! to what the viewer wants, the encoder, and the bitrate it gets.

use std::time::{Duration, Instant};

use yuv::{
    BufferStoreMut, YuvConversionMode, YuvPlanarImageMut, YuvRange, YuvStandardMatrix, bgra_to_yuv420, rgba_to_yuv420,
};

/// The longest side sent, whatever the viewer allows: beyond it, encoding
/// in software falls behind.
const LONGEST: u32 = 2560;

/// A picture in I420, its planes packed one after another. Sides are even.
#[derive(Default, Clone, PartialEq, Debug)]
pub struct Yuv {
    pub width: u32,
    pub height: u32,
    data: Vec<u8>,
}

impl Yuv {
    fn sized(&mut self, width: u32, height: u32) {
        (self.width, self.height) = (width, height);
        self.data.resize((width * height + 2 * (width / 2) * (height / 2)) as usize, 0);
    }

    fn planes(&self) -> (&[u8], &[u8], &[u8]) {
        let (y, uv) = self.data.split_at((self.width * self.height) as usize);
        let (u, v) = uv.split_at(uv.len() / 2);
        (y, u, v)
    }

    fn planes_mut(&mut self) -> (&mut [u8], &mut [u8], &mut [u8]) {
        let (y, uv) = self.data.split_at_mut((self.width * self.height) as usize);
        let half = uv.len() / 2;
        let (u, v) = uv.split_at_mut(half);
        (y, u, v)
    }

    /// Convert 32 bit pixels (BGRx, or RGBx with `red_first`). An odd last
    /// row or column is left out. BT.601, which is what VP8 defines.
    pub fn convert(&mut self, pixels: &[u8], stride: u32, width: u32, height: u32, red_first: bool) -> Option<()> {
        let (w, h) = (width & !1, height & !1);
        if w == 0 || h == 0 {
            return None;
        }
        self.sized(w, h);
        let (y, u, v) = self.planes_mut();
        let mut out = YuvPlanarImageMut {
            y_plane: BufferStoreMut::Borrowed(y),
            y_stride: w,
            u_plane: BufferStoreMut::Borrowed(u),
            u_stride: w / 2,
            v_plane: BufferStoreMut::Borrowed(v),
            v_stride: w / 2,
            width: w,
            height: h,
        };
        let convert = if red_first { rgba_to_yuv420 } else { bgra_to_yuv420 };
        let mode = YuvConversionMode::Balanced;
        convert(&mut out, pixels, stride, YuvRange::Limited, YuvStandardMatrix::Bt601, mode).ok()
    }

    /// This picture at `width` by `height`, no larger than it is.
    pub fn scaled_into(&self, out: &mut Yuv, width: u32, height: u32) {
        out.sized(width, height);
        let (from, to) = (self.planes(), out.planes_mut());
        let (sw, sh, w, h) = (self.width as usize, self.height as usize, width as usize, height as usize);
        shrink(from.0, sw, sh, to.0, w, h);
        shrink(from.1, sw / 2, sh / 2, to.1, w / 2, h / 2);
        shrink(from.2, sw / 2, sh / 2, to.2, w / 2, h / 2);
    }
}

/// The size to send a `width` by `height` screen at, inside the viewer's
/// limits (0: any) and with the same shape. Never larger, always even.
pub fn fit(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    let limit = |m: u32| if m == 0 { LONGEST } else { m.min(LONGEST) };
    let scale =
        (f64::from(limit(max_width)) / f64::from(width)).min(f64::from(limit(max_height)) / f64::from(height)).min(1.0);
    let side = |s: u32| ((f64::from(s) * scale).round() as u32 & !1).max(2);
    (side(width), side(height))
}

/// Each output pixel's source pixels and their weights (of 256).
fn spans(from: usize, to: usize) -> Vec<(usize, Vec<u32>)> {
    (0..to)
        .map(|i| {
            let (a, b) = ((i * from) as f64 / to as f64, ((i + 1) * from) as f64 / to as f64);
            let first = a as usize;
            let last = (b.ceil() as usize).min(from);
            let mut weights: Vec<u32> = (first..last)
                .map(|p| ((b.min((p + 1) as f64) - a.max(p as f64)) / (b - a) * 256.0).round() as u32)
                .collect();
            // Rounding must not change the brightness.
            let sum: u32 = weights.iter().sum();
            let middle = weights.len() / 2;
            weights[middle] = weights[middle] + 256 - sum;
            (first, weights)
        })
        .collect()
}

/// Scale one plane down, each pixel the average of what it covers: text
/// stays readable, where picking pixels would drop strokes.
fn shrink(src: &[u8], sw: usize, sh: usize, dst: &mut [u8], w: usize, h: usize) {
    let (columns, rows) = (spans(sw, w), spans(sh, h));
    let mut line = vec![0u32; sw];
    for (out, (first, weights)) in dst.chunks_exact_mut(w).zip(&rows) {
        line.fill(0);
        for (row, weight) in src.chunks_exact(sw).skip(*first).zip(weights) {
            for (sum, p) in line.iter_mut().zip(row) {
                *sum += u32::from(*p) * weight;
            }
        }
        for (pixel, (first, weights)) in out.iter_mut().zip(&columns) {
            let sum: u32 = line[*first..].iter().zip(weights).map(|(s, weight)| s * weight).sum();
            *pixel = ((sum + (1 << 15)) >> 16).min(255) as u8;
        }
    }
}

mod ffi {
    #[repr(C)]
    pub struct Encoder {
        _private: [u8; 0],
    }
    unsafe extern "C" {
        pub fn noscat_encoder_new(width: u32, height: u32, kbps: u32, threads: u32) -> *mut Encoder;
        pub fn noscat_encoder_free(e: *mut Encoder);
        pub fn noscat_encoder_rate(e: *mut Encoder, kbps: u32) -> i32;
        pub fn noscat_encoder_encode(
            e: *mut Encoder,
            y: *const u8,
            u: *const u8,
            v: *const u8,
            y_stride: i32,
            uv_stride: i32,
            pts_ms: i64,
            duration_ms: std::ffi::c_ulong,
            keyframe: i32,
            data: *mut *const u8,
            len: *mut usize,
            is_key: *mut i32,
        ) -> i32;
    }
}

/// libvpx's VP8 encoder for pictures of one size. The first picture is a
/// keyframe; later ones only when asked.
pub struct Encoder {
    raw: *mut ffi::Encoder,
    pub width: u32,
    pub height: u32,
    last_pts: i64,
}

impl Encoder {
    pub fn new(width: u32, height: u32, kbps: u32) -> Option<Self> {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4) as u32;
        // SAFETY: plain values; null is handled.
        let raw = unsafe { ffi::noscat_encoder_new(width, height, kbps, threads) };
        (!raw.is_null()).then_some(Self { raw, width, height, last_pts: -1 })
    }

    pub fn set_rate(&mut self, kbps: u32) {
        // SAFETY: `raw` lives as long as self.
        unsafe { ffi::noscat_encoder_rate(self.raw, kbps) };
    }

    /// Encode a picture shown at `at_ms` (since any fixed start). The data,
    /// and whether it is a keyframe.
    pub fn encode(&mut self, picture: &Yuv, at_ms: i64, keyframe: bool) -> Option<(Vec<u8>, bool)> {
        if (picture.width, picture.height) != (self.width, self.height) {
            return None;
        }
        // libvpx refuses a time that does not move on.
        let pts = at_ms.max(self.last_pts + 1);
        let duration = (pts - self.last_pts).clamp(1, 200);
        self.last_pts = pts;
        let (y, u, v) = picture.planes();
        let (mut data, mut len, mut is_key) = (std::ptr::null(), 0usize, 0i32);
        // SAFETY: the planes are as large as the encoder's size says
        // (checked above), and it only reads them during the call.
        let r = unsafe {
            ffi::noscat_encoder_encode(
                self.raw,
                y.as_ptr(),
                u.as_ptr(),
                v.as_ptr(),
                self.width as i32,
                (self.width / 2) as i32,
                pts,
                duration as std::ffi::c_ulong,
                i32::from(keyframe),
                &mut data,
                &mut len,
                &mut is_key,
            )
        };
        if r != 0 || data.is_null() {
            return None;
        }
        // SAFETY: the encoder's packet, valid until the next call.
        Some((unsafe { std::slice::from_raw_parts(data, len) }.to_vec(), is_key != 0))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: made by noscat_encoder_new, freed once.
        unsafe { ffi::noscat_encoder_free(self.raw) };
    }
}

/// The bitrate: down quickly while the viewer cannot keep up, back up
/// slowly once it can.
pub struct Rate {
    pub kbps: u32,
    most: u32,
    behind_since: Option<Instant>,
    changed: Instant,
}

/// A viewer that is behind for this long gets less.
const BEHIND: Duration = Duration::from_millis(250);
/// This long without falling behind allows more.
const STEADY: Duration = Duration::from_secs(4);
const LEAST: u32 = 400;

impl Rate {
    pub fn new(width: u32, height: u32, fps: u32, now: Instant) -> Self {
        let most = (u64::from(width * height) * u64::from(fps) * 12 / 100_000).clamp(1_000, 16_000) as u32;
        Self { kbps: most, most, behind_since: None, changed: now }
    }

    /// Whether a picture is held back right now. The new rate, when it
    /// changes.
    pub fn note(&mut self, behind: bool, now: Instant) -> Option<u32> {
        let next = if behind {
            let since = *self.behind_since.get_or_insert(now);
            if now - since.max(self.changed) < BEHIND {
                return None;
            }
            (self.kbps * 7 / 10).max(LEAST)
        } else {
            let was = self.behind_since.take();
            if was.is_some_and(|since| now - since >= BEHIND) {
                self.changed = now;
            }
            if now - self.changed < STEADY {
                return None;
            }
            (self.kbps * 5 / 4).min(self.most)
        };
        self.changed = now;
        (next != self.kbps).then(|| {
            self.kbps = next;
            next
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window on a dark desktop, moved by `at`.
    fn desktop(width: u32, height: u32, at: u32) -> Vec<u8> {
        (0..height)
            .flat_map(|y| {
                (0..width).flat_map(move |x| {
                    let inside = (40 + at..240 + at).contains(&x) && (30..150).contains(&y);
                    if inside { [240, 240, 240, 255] } else { [46, 30, 30, 255] }
                })
            })
            .collect()
    }

    #[test]
    fn sizes_fit_the_viewer() {
        assert_eq!(fit(1920, 1200, 0, 0), (1920, 1200));
        assert_eq!(fit(1920, 1200, 1280, 0), (1280, 800));
        assert_eq!(fit(1920, 1200, 1080, 2400), (1080, 674), "even");
        assert_eq!(fit(3840, 2160, 0, 0), (2560, 1440), "more is too slow");
        assert_eq!(fit(1366, 768, 4000, 4000), (1366, 768), "never larger");
        assert_eq!(fit(1921, 1081, 0, 0), (1920, 1080));
        assert_eq!(fit(8192, 2, 1, 1), (2, 2));
    }

    #[test]
    fn conversion_keeps_colours_and_scaling_keeps_brightness() {
        let mut yuv = Yuv::default();
        // Pure red, both ways round, in BT.601.
        let red = |px: [u8; 4]| px.repeat(65 * 33);
        for (pixels, red_first) in [(red([0, 0, 255, 0]), false), (red([255, 0, 0, 0]), true)] {
            yuv.convert(&pixels, 65 * 4, 65, 33, red_first).unwrap();
            assert_eq!((yuv.width, yuv.height), (64, 32));
            let (y, u, v) = yuv.planes();
            assert!(y[0].abs_diff(81) <= 1 && u[0].abs_diff(90) <= 1 && v[0].abs_diff(240) <= 1);
        }
        let mut small = Yuv::default();
        yuv.scaled_into(&mut small, 22, 10);
        assert!(small.planes().0.iter().all(|p| p.abs_diff(yuv.planes().0[0]) <= 1));
        // Half black, half white averages where the edge falls.
        let mut out = [0u8; 3];
        shrink(&[0, 0, 0, 255, 255, 255], 6, 1, &mut out, 3, 1);
        assert_eq!(out, [0, 128, 255]);
    }

    #[test]
    fn encodes_a_keyframe_then_small_changes() {
        let mut enc = Encoder::new(640, 400, 2000).unwrap();
        let mut yuv = Yuv::default();
        let mut sizes = Vec::new();
        for i in 0..10u32 {
            yuv.convert(&desktop(640, 400, i), 640 * 4, 640, 400, false).unwrap();
            // Two pictures in one millisecond are both encoded.
            let (data, key) = enc.encode(&yuv, i64::from(i / 2), false).unwrap();
            assert_eq!(key, i == 0);
            assert_eq!(data[0] & 1, u8::from(i != 0), "the frame tag agrees");
            sizes.push(data.len());
        }
        assert!(sizes[1..].iter().all(|s| *s < sizes[0]), "{sizes:?}");
        enc.set_rate(500);
        assert!(enc.encode(&yuv, 400, true).unwrap().1, "asked for");
        yuv.convert(&desktop(320, 200, 0), 320 * 4, 320, 200, false).unwrap();
        assert!(enc.encode(&yuv, 500, false).is_none(), "another size");
    }

    #[test]
    fn the_rate_follows_the_viewer() {
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let mut r = Rate::new(1920, 1200, 30, t);
        assert_eq!(r.kbps, 8294);
        assert_eq!(r.note(true, ms(0)), None);
        assert_eq!(r.note(false, ms(100)), None, "a hiccup changes nothing");
        assert_eq!(r.note(true, ms(200)), None);
        assert_eq!(r.note(true, ms(460)), Some(5805));
        assert_eq!(r.note(true, ms(500)), None, "one step at a time");
        assert_eq!(r.note(true, ms(720)), Some(4063));
        assert_eq!(r.note(false, ms(800)), None);
        assert_eq!(r.note(false, ms(4000)), None);
        assert_eq!(r.note(false, ms(4900)), Some(5078));
        for i in 2..10 {
            r.note(false, ms(4900 * i));
        }
        assert_eq!(r.kbps, 8294, "and no further than the most");
        for i in 0..100 {
            r.note(true, ms(60_000 + i * 300));
        }
        assert_eq!(r.kbps, LEAST);
    }
}
