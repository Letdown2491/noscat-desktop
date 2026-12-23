//! From a member's VP8 pictures to ones the window can draw.

use yuv::{YuvPlanarImage, YuvRange, YuvStandardMatrix, yuv420_to_bgra};

mod ffi {
    #[repr(C)]
    pub struct Decoder {
        _private: [u8; 0],
    }
    unsafe extern "C" {
        pub fn noscat_decoder_new(threads: u32) -> *mut Decoder;
        pub fn noscat_decoder_free(d: *mut Decoder);
        pub fn noscat_decoder_decode(
            d: *mut Decoder,
            data: *const u8,
            len: u32,
            planes: *mut *const u8,
            strides: *mut i32,
            size: *mut u32,
        ) -> i32;
    }
}

pub struct Decoder(std::ptr::NonNull<ffi::Decoder>);

// SAFETY: libvpx's decoder has no ties to the thread that made it.
unsafe impl Send for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: made by noscat_decoder_new, and freed once.
        unsafe { ffi::noscat_decoder_free(self.0.as_ptr()) }
    }
}

impl Decoder {
    pub fn new() -> Option<Self> {
        let threads = std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 4)) as u32;
        // SAFETY: plain values; null on failure.
        std::ptr::NonNull::new(unsafe { ffi::noscat_decoder_new(threads) }).map(Self)
    }

    /// Decode one picture, to BGRA (which GPUI wants in an `RgbaImage`).
    /// `Ok(None)` when it shows nothing; an error means that only a
    /// keyframe helps now.
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<image::RgbaImage>, ()> {
        let (mut planes, mut strides, mut size) = ([std::ptr::null(); 3], [0i32; 2], [0u32; 2]);
        let len = u32::try_from(data.len()).map_err(|_| ())?;
        // SAFETY: the pointers are good for the call, the arrays as long as
        // the C side says.
        let got = unsafe {
            ffi::noscat_decoder_decode(
                self.0.as_ptr(),
                data.as_ptr(),
                len,
                planes.as_mut_ptr(),
                strides.as_mut_ptr(),
                size.as_mut_ptr(),
            )
        };
        match got {
            0 => return Ok(None),
            1 => {}
            _ => return Err(()),
        }
        let [width, height] = size;
        let [y_stride, uv_stride] = [strides[0] as u32, strides[1] as u32];
        // SAFETY: libvpx's planes, `stride` bytes for each row, untouched
        // until the next call, which needs `&mut self`.
        let plane = |i: usize, stride: u32, rows: u32| unsafe {
            std::slice::from_raw_parts::<u8>(planes[i], stride as usize * rows as usize)
        };
        let picture = YuvPlanarImage {
            y_plane: plane(0, y_stride, height),
            y_stride,
            u_plane: plane(1, uv_stride, height.div_ceil(2)),
            u_stride: uv_stride,
            v_plane: plane(2, uv_stride, height.div_ceil(2)),
            v_stride: uv_stride,
            width,
            height,
        };
        let mut out = image::RgbaImage::new(width, height);
        yuv420_to_bgra(&picture, &mut out, width * 4, YuvRange::Limited, YuvStandardMatrix::Bt601).map_err(|_| ())?;
        Ok(Some(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::video::{Encoder, Yuv};

    #[test]
    fn what_is_encoded_comes_back() {
        let (w, h) = (320u32, 180u32);
        // Blue on the left, red on the right, as BGRx.
        let pixels: Vec<u8> =
            (0..w * h).flat_map(|i| if i % w < w / 2 { [200, 30, 20, 0] } else { [20, 30, 200, 0] }).collect();
        let mut yuv = Yuv::default();
        yuv.convert(&pixels, w * 4, w, h, false).unwrap();
        let mut encoder = Encoder::new(w, h, 4000).unwrap();
        let mut decoder = Decoder::new().unwrap();
        let mut last = None;
        for i in 0..5 {
            let (data, _) = encoder.encode(&yuv, i * 33, false).unwrap();
            last = decoder.decode(&data).unwrap();
        }
        let out = last.expect("a picture");
        assert_eq!(out.dimensions(), (w, h));
        for (x, want) in [(40, [200u8, 30, 20, 255]), (280, [20, 30, 200, 255])] {
            let got = out.get_pixel(x, 90).0;
            assert!(got.iter().zip(want).all(|(g, w)| g.abs_diff(w) < 12), "{got:?}, not {want:?}");
        }
        // Rubbish is an error, and a keyframe mends it.
        assert!(decoder.decode(&[0xff; 40]).is_err());
        let mut encoder = Encoder::new(w, h, 4000).unwrap();
        assert!(decoder.decode(&encoder.encode(&yuv, 0, false).unwrap().0).unwrap().is_some());
    }
}
