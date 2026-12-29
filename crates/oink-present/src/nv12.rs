//! Prepare window-sized pixels on each software decoder's thread. The shared
//! event loop can then copy matching DIBs without serially scaling four images.

/// Video-range BT.709 to top-down XRGB32.
#[inline]
pub(crate) fn xrgb(y: i32, u: i32, v: i32) -> u32 {
    let component = |c: i32| (c >> 8).clamp(0, 255) as u32;
    let l = 298 * (y - 16) + 128;
    let (u, v) = (u - 128, v - 128);
    component(l + 459 * v) << 16 | component(l - 55 * u - 136 * v) << 8 | component(l + 541 * u)
}

#[derive(Clone, Copy)]
struct Tap {
    first: usize,
    second: usize,
    weight: i32,
}

impl Tap {
    // Map output pixel centres to source pixel centres in 8-bit fixed point.
    // Only used for reduction, so both edges lie within the source plane.
    fn new(i: usize, source: usize, dest: usize) -> Self {
        let pos = (2 * i + 1) * source * 128 / dest - 128;
        let first = pos >> 8;
        Self {
            first,
            second: (first + 1).min(source - 1),
            weight: (pos & 255) as i32,
        }
    }

    #[inline]
    fn mix(self, a: i32, b: i32) -> i32 {
        a + (((b - a) * self.weight + 128) >> 8)
    }
}

/// Bilinear minification directly from validated NV12. Interpolate the two
/// chroma components over the same footprint as luma, respecting their 2x2
/// sampling. Do not allocate a full-size RGB intermediate.
pub(crate) fn reduce(y: &[u8], uv: &[u8], stride: usize, source: (usize, usize), dest: (usize, usize)) -> Vec<u32> {
    let (w, h) = dest;
    let columns: Vec<_> = (0..w).map(|x| Tap::new(x, source.0, w)).collect();
    let mut pixels = vec![0u32; w * h];
    for (row, output) in pixels.chunks_exact_mut(w).enumerate() {
        let v = Tap::new(row, source.1, h);
        let y0 = &y[v.first * stride..];
        let y1 = &y[v.second * stride..];
        let uv0 = &uv[v.first / 2 * stride..];
        let uv1 = &uv[v.second / 2 * stride..];
        for (&u, p) in columns.iter().zip(output) {
            let sample = |a: &[u8], b: &[u8], x: usize, z: usize| {
                let top = u.mix(a[x].into(), a[z].into());
                let bottom = u.mix(b[x].into(), b[z].into());
                v.mix(top, bottom)
            };
            *p = xrgb(
                sample(y0, y1, u.first, u.second),
                sample(uv0, uv1, u.first & !1, u.second & !1),
                sample(uv0, uv1, u.first | 1, u.second | 1),
            );
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_size_is_exact_and_two_to_one_filters_single_pixel_stripes() {
        let luma = [16, 235, 16, 235, 0, 0, 16, 235, 16, 235, 0, 0];
        let chroma = [128, 128, 128, 128, 0, 0];
        let image = reduce(&luma, &chroma, 6, (4, 2), (4, 2));
        assert_eq!(image, [0, 0xffffff, 0, 0xffffff, 0, 0xffffff, 0, 0xffffff]);
        assert_eq!(reduce(&luma, &chroma, 6, (4, 2), (2, 1)), [0x808080; 2]);
    }

    #[test]
    fn odd_destination_uses_both_edges_and_never_reads_coded_padding() {
        let y = [110; 8 * 4];
        let mut uv = [128; 8 * 2];
        uv[1] = 240;
        uv[8 + 4] = 230;
        let pixels = reduce(&y, &uv, 8, (6, 4), (3, 3));
        assert_eq!(pixels.len(), 9);
        assert_eq!(pixels[0], xrgb(110, 128, 240));
        assert_eq!(pixels[4], xrgb(110, 128, 128));
        assert_eq!(pixels[8], xrgb(110, 230, 128));
        let out = reduce(&[79; 5 * 6], &[128; 3 * 6], 6, (5, 5), (4, 3));
        assert_eq!(out, [xrgb(79, 128, 128); 12]);
    }
}
