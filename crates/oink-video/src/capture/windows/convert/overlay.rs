//! Clip the sampled hot spot to the physical desktop before video scaling.
//! Both the staging tile and the CPU converter use the same BGRA blend.

use crate::cursor::CursorSample;

pub(super) struct Overlay<'a> {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pixels: &'a [u8],
    stride: usize,
}

fn axis(point: u16, extent: u32, hot: u16, side: u16) -> (u32, u32, u32) {
    // Invert normalized_cursor's rounding, including the rightmost code.
    let max = u64::from(u16::MAX);
    let position = ((u64::from(point) * u64::from(extent) + max / 2) / max) as u32;
    let position = position.min(extent - 1);
    let origin = position.saturating_sub(u32::from(hot));
    let skip = u32::from(hot).saturating_sub(position);
    (origin, skip, (u32::from(side) - skip).min(extent - origin))
}

impl<'a> Overlay<'a> {
    pub(super) fn new(cursor: &'a CursorSample, (width, height): (u32, u32)) -> Option<Self> {
        let CursorSample::Visible { x, y, bitmap } = cursor else {
            return None;
        };
        if !bitmap.valid() || width == 0 || height == 0 {
            return None;
        }
        let (x, left, width) = axis(*x, width, bitmap.hot_x, bitmap.width);
        let (y, top, height) = axis(*y, height, bitmap.hot_y, bitmap.height);
        let stride = usize::from(bitmap.width) * 4;
        Some(Self {
            x,
            y,
            width,
            height,
            pixels: &bitmap.bgra[top as usize * stride + left as usize * 4..],
            stride,
        })
    }

    /// The destination starts at the clipped top left. Its pitch can be the
    /// width of the whole desktop or just the width of the visible tile.
    pub(super) fn blend(&self, destination: &mut [u8], pitch: usize) {
        let bytes = self.width as usize * 4;
        for row in 0..self.height as usize {
            let source = &self.pixels[row * self.stride..][..bytes];
            let target = &mut destination[row * pitch..][..bytes];
            for (src, dst) in source.as_chunks::<4>().0.iter().zip(target.as_chunks_mut::<4>().0) {
                if src[3] == 0 {
                    continue;
                }
                // The bitmap is already premultiplied. The desktop is opaque.
                let inverse = 255 - u16::from(src[3]);
                for channel in 0..3 {
                    let background = (u16::from(dst[channel]) * inverse + 127) / 255;
                    dst[channel] = src[channel].saturating_add(background as u8);
                }
                dst[3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::CursorBitmap;
    use std::sync::Arc;

    fn cursor(point: u16) -> CursorSample {
        CursorSample::Visible {
            x: point,
            y: point,
            bitmap: Arc::new(CursorBitmap {
                width: 3,
                height: 3,
                hot_x: 1,
                hot_y: 1,
                bgra: (0..9).flat_map(|n| [n, 0, 0, 255]).collect(),
            }),
        }
    }

    #[test]
    fn clips_opposite_corners_without_shifting_the_hot_spot() {
        for (point, origin, expected) in [(0, 0, [4, 5, 7, 8]), (u16::MAX, 6, [0, 1, 3, 4])] {
            let sample = cursor(point);
            let image = Overlay::new(&sample, (8, 8)).unwrap();
            assert_eq!((image.x, image.y, image.width, image.height), (origin, origin, 2, 2));
            let mut tile = [0; 16];
            image.blend(&mut tile, 8);
            assert_eq!([tile[0], tile[4], tile[8], tile[12]], expected);
        }
        let sample = cursor(32768);
        let image = Overlay::new(&sample, (1, 1)).unwrap();
        assert_eq!((image.x, image.y, image.width, image.height), (0, 0, 1, 1));
        assert_eq!(image.pixels[0], 4);
        assert!(Overlay::new(&CursorSample::Hidden, (8, 8)).is_none());
    }

    #[test]
    fn blends_premultiplied_pixels_once_without_touching_padding() {
        let sample = CursorSample::Visible {
            x: 32768,
            y: 32768,
            bitmap: Arc::new(CursorBitmap {
                width: 2,
                height: 2,
                hot_x: 1,
                hot_y: 0,
                bgra: Arc::from([0, 0, 0, 0, 100, 30, 0, 128, 12, 34, 56, 255, 0, 0, 0, 0]),
            }),
        };
        let image = Overlay::new(&sample, (8, 8)).unwrap();
        assert_eq!((image.x, image.y), (3, 4));
        let mut target = [20, 40, 255, 255].repeat(6);
        image.blend(&mut target, 12);
        assert_eq!(&target[4..8], &[110, 50, 127, 255]);
        assert_eq!(&target[12..16], &[12, 34, 56, 255]);
        for index in [0, 8, 16, 20] {
            assert_eq!(&target[index..index + 4], &[20, 40, 255, 255]);
        }
    }

    #[test]
    fn recovers_physical_pixels_on_a_wide_desktop() {
        for x in 0..3840 {
            let code = (f64::from(x) / 3840.0 * f64::from(u16::MAX)).round() as u16;
            assert_eq!(axis(code, 3840, 0, 1), (x, 0, 1));
        }
    }
}
