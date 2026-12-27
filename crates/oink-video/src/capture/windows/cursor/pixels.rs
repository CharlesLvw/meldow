//! Native cursor DIBs and the video cursor both have their first row at
//! the top. Monochrome scan lines are padded to a 32-bit boundary.
use crate::cursor::{CursorBitmap, MAX_BITMAP_SIDE};

/// Bound the native allocation before asking GDI to copy a custom cursor.
pub(super) const MAX_SOURCE_SIDE: usize = 1024;

pub(super) fn mask_stride(width: usize) -> usize {
    width.div_ceil(32) * 4
}

pub(super) fn has_alpha(color: &[u8]) -> bool {
    color.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0)
}

fn color_pixels(mut bgra: Vec<u8>, width: usize, height: usize, mask: &[u8]) -> Option<Vec<u8>> {
    if bgra.len() != width * height * 4 {
        return None;
    }
    let stride = mask_stride(width);
    let alpha = has_alpha(&bgra);
    if !alpha && mask.len() != stride * height {
        return None;
    }
    // Windows alpha cursors normally already use premultiplied channels.
    // A component exceeding its nonzero alpha identifies straight color.
    let straight = alpha
        && bgra
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[3] > 0 && p[..3].iter().any(|&c| c > p[3]));
    for (i, pixel) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        if !alpha {
            let (x, y) = (i % width, i / width);
            pixel[3] = if bit(mask, stride, x, y) { 0 } else { 255 };
        }
        let opacity = pixel[3];
        if opacity == 0 {
            *pixel = [0; 4];
        } else if straight && opacity != 255 {
            for c in &mut pixel[..3] {
                *c = ((u16::from(*c) * u16::from(opacity) + 127) / 255) as u8;
            }
        }
    }
    Some(bgra)
}

fn bit(plane: &[u8], stride: usize, x: usize, y: usize) -> bool {
    plane[y * stride + x / 8] & (0x80 >> (x % 8)) != 0
}

fn monochrome(width: usize, height: usize, masks: &[u8]) -> Option<Vec<u8>> {
    let stride = mask_stride(width);
    if masks.len() != stride * height * 2 {
        return None;
    }
    let (and, xor) = masks.split_at(stride * height);
    let inverted = |x, y| bit(and, stride, x, y) && bit(xor, stride, x, y);
    let mut pixels = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            const BLACK: [u8; 4] = [0, 0, 0, 255];
            const WHITE: [u8; 4] = [255; 4];
            let pixel = match (bit(and, stride, x, y), bit(xor, stride, x, y)) {
                (false, false) => BLACK,
                (false, true) => WHITE,
                // The wire format has no destination-invert operation. Give
                // inverted strokes a light outline so they work on dark fills.
                (true, true) => BLACK,
                (true, false)
                    if (x > 0 && inverted(x - 1, y))
                        || (y > 0 && inverted(x, y - 1))
                        || (x + 1 < width && inverted(x + 1, y))
                        || (y + 1 < height && inverted(x, y + 1)) =>
                {
                    WHITE
                }
                (true, false) => [0; 4],
            };
            pixels.extend_from_slice(&pixel);
        }
    }
    Some(pixels)
}

/// Average covered source pixels in premultiplied space. A one-pixel
/// insertion caret must survive downsampling even between sample centres.
fn resize(src: &[u8], (sw, sh): (usize, usize), (dw, dh): (usize, usize)) -> Vec<u8> {
    let mut out = Vec::with_capacity(dw * dh * 4);
    let area = sw * sh;
    for y in 0..dh {
        let (top, bottom) = (y * sh, (y + 1) * sh);
        for x in 0..dw {
            let (left, right) = (x * sw, (x + 1) * sw);
            let mut sum = [0usize; 4];
            for sy in top / dh..bottom.div_ceil(dh) {
                let dy = bottom.min((sy + 1) * dh) - top.max(sy * dh);
                for sx in left / dw..right.div_ceil(dw) {
                    let dx = right.min((sx + 1) * dw) - left.max(sx * dw);
                    let base = (sy * sw + sx) * 4;
                    for channel in 0..4 {
                        sum[channel] += usize::from(src[base + channel]) * dx * dy;
                    }
                }
            }
            out.extend(sum.map(|c| ((c + area / 2) / area) as u8));
        }
    }
    out
}

pub(super) fn bitmap(
    size: (usize, usize),
    hotspot: (u32, u32),
    scale: f64,
    color: Option<Vec<u8>>,
    mask: &[u8],
) -> Option<CursorBitmap> {
    let (width, height) = size;
    if !(1..=MAX_SOURCE_SIDE).contains(&width)
        || !(1..=MAX_SOURCE_SIDE).contains(&height)
        || !scale.is_finite()
        || scale <= 0.
        || hotspot.0 as usize >= width
        || hotspot.1 as usize >= height
    {
        return None;
    }
    let pixels = match color {
        Some(bgra) => color_pixels(bgra, width, height, mask)?,
        None => monochrome(width, height, mask)?,
    };
    let limit = f64::from(MAX_BITMAP_SIDE);
    let scale = scale.min(limit / width.max(height) as f64);
    let dimension = |pixels: usize| (pixels as f64 * scale).ceil().clamp(1., limit) as u16;
    let (width, height) = (dimension(width), dimension(height));
    let target = (usize::from(width), usize::from(height));
    let pixels = if target == size {
        pixels
    } else {
        resize(&pixels, size, target)
    };
    let hot = |pixel: u32, length: u16| ((f64::from(pixel) * scale).round() as u16).min(length - 1);
    Some(CursorBitmap {
        width,
        height,
        hot_x: hot(hotspot.0, width),
        hot_y: hot(hotspot.1, height),
        bgra: pixels.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpha_takes_precedence_over_the_mask_and_is_premultiplied_once() {
        let image = bitmap(
            (2, 1),
            (0, 0),
            1.,
            Some(vec![255, 64, 32, 128, 45, 80, 12, 0]),
            &[255; 4],
        )
        .unwrap();
        assert_eq!(image.bgra.as_ref(), &[128, 32, 16, 128, 0, 0, 0, 0]);
        let premultiplied = bitmap((2, 1), (0, 0), 1., Some(image.bgra.to_vec()), &[]).unwrap();
        assert_eq!(image, premultiplied);
    }

    #[test]
    fn zero_alpha_legacy_color_obeys_the_padded_top_down_mask() {
        let mut color = Vec::new();
        for i in 0..18 {
            color.extend([i + 1, 2, 3, 0]);
        }
        let mask = [0x80, 0x80, 0xff, 0xff, 0x40, 0, 0xff, 0xff];
        let image = bitmap((9, 2), (1, 0), 1., Some(color), &mask).unwrap();
        for (i, pixel) in image.bgra.as_chunks::<4>().0.iter().enumerate() {
            let expected = if matches!(i, 0 | 8 | 10) {
                [0; 4]
            } else {
                [i as u8 + 1, 2, 3, 255]
            };
            assert_eq!(*pixel, expected);
        }
    }

    #[test]
    fn monochrome_masks_keep_black_white_transparency_and_visible_invert_strokes() {
        // Black, white, clear, clear, invert, clear, clear.
        let mask = [0b0011_1110, 0, 0, 0, 0b0100_1000, 0, 0, 0];
        let image = bitmap((7, 1), (4, 0), 1., None, &mask).unwrap();
        let black = [0, 0, 0, 255];
        let white = [255; 4];
        let clear = [0; 4];
        assert_eq!(
            image.bgra.as_chunks::<4>().0,
            &[black, white, clear, white, black, white, clear]
        );
        let transparent = bitmap((1, 1), (0, 0), 1., None, &[255, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        assert!(!has_alpha(&transparent.bgra));
    }

    #[test]
    fn shrink_large_shapes_and_map_the_hotspot_to_the_encoded_display() {
        let mut pixels = vec![0; 128 * 96 * 4];
        pixels[..4].fill(255);
        let image = bitmap((128, 96), (127, 30), 2., Some(pixels), &[]).unwrap();
        assert_eq!((image.width, image.height, image.hot_x, image.hot_y), (64, 48, 63, 15));
        assert_eq!(&image.bgra[..4], &[64; 4]);
        let image = bitmap((8, 5), (4, 3), 0.6, Some(vec![255; 8 * 5 * 4]), &[]).unwrap();
        assert_eq!((image.width, image.height, image.hot_x, image.hot_y), (5, 3, 2, 2));
        assert!(image.bgra.iter().all(|&b| b == 255));
    }

    #[test]
    fn rejects_truncated_planes_invalid_sizes_and_hotspots() {
        assert!(bitmap((1, 1), (0, 0), 1., None, &[0; 7]).is_none());
        assert!(bitmap((1, 1), (0, 0), 1., Some(vec![1, 2, 3]), &[]).is_none());
        assert!(bitmap((1, 1), (0, 0), 1., Some(vec![0; 4]), &[0; 3]).is_none());
        assert!(bitmap((0, 1), (0, 0), 1., None, &[]).is_none());
        assert!(bitmap((usize::MAX, 1), (0, 0), 1., None, &[]).is_none());
        assert!(bitmap((1, 1), (1, 0), 1., None, &[0; 8]).is_none());
        assert!(bitmap((1, 1), (0, 0), f64::NAN, None, &[0; 8]).is_none());
    }
}
