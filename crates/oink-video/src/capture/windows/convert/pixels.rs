//! Row-pitched BGRA to tightly packed NV12 for adapters without a D3D11
//! video processor. The hot path for equal sizes does no resampling.

use anyhow::{Result, ensure};

pub(super) fn bytes((width, height): (u32, u32)) -> Result<usize> {
    ensure!(
        (2..=4096).contains(&width)
            && (2..=4096).contains(&height)
            && width.is_multiple_of(2)
            && height.is_multiple_of(2)
            && width * height <= 3840 * 2160,
        "invalid NV12 dimensions"
    );
    Ok((width * height * 3 / 2) as usize)
}

pub(super) fn black(frame: &mut [u8]) {
    let (y, uv) = frame.split_at_mut(frame.len() / 3 * 2);
    y.fill(16);
    uv.fill(128);
}

/// Fixed-point BT.709 studio-range coefficients for full-range RGB. Average
/// chroma over each 2x2 square before rounding, keeping solid greys neutral.
fn luma([b, g, r]: [i32; 3]) -> u8 {
    (16 + ((11966 * r + 40254 * g + 4064 * b + 32768) >> 16)) as u8
}

fn chroma(pixels: [[i32; 3]; 4]) -> [u8; 2] {
    let [mut b, mut g, mut r] = [0; 3];
    for [blue, green, red] in pixels {
        b += blue;
        g += green;
        r += red;
    }
    [
        (128 + ((28784 * b - 22189 * g - 6595 * r + 131072) >> 18)) as u8,
        (128 + ((28784 * r - 26145 * g - 2639 * b + 131072) >> 18)) as u8,
    ]
}

fn write(frame: &mut [u8], (width, height): (usize, usize), sample: impl Fn(usize, usize) -> [i32; 3]) {
    let (y, uv) = frame.split_at_mut(width * height);
    for row in (0..height).step_by(2) {
        let (upper, lower) = y[row * width..(row + 2) * width].split_at_mut(width);
        let color = &mut uv[row / 2 * width..(row / 2 + 1) * width];
        for x in (0..width).step_by(2) {
            let a = sample(x, row);
            let b = sample(x + 1, row);
            let c = sample(x, row + 1);
            let d = sample(x + 1, row + 1);
            upper[x] = luma(a);
            upper[x + 1] = luma(b);
            lower[x] = luma(c);
            lower[x + 1] = luma(d);
            [color[x], color[x + 1]] = chroma([a, b, c, d]);
        }
    }
}

/// Separable box filter on reduction, linear interpolation at pixel centres
/// on enlargement. The weights of every destination pixel sum to 256.
struct Axis {
    offsets: Vec<usize>,
    samples: Vec<(usize, i32)>,
}

impl Axis {
    fn new(source: usize, destination: usize) -> Self {
        let mut offsets = Vec::with_capacity(destination + 1);
        let mut samples = Vec::with_capacity(source + destination);
        for index in 0..destination {
            offsets.push(samples.len());
            if source > destination {
                let start = index * source;
                let end = start + source;
                let mut total = 0;
                for tap in start / destination..end.div_ceil(destination) {
                    let covered = ((tap + 1) * destination).min(end) - start;
                    let quantized = ((covered * 256 + source / 2) / source) as i32;
                    if quantized > total {
                        samples.push((tap, quantized - total));
                        total = quantized;
                    }
                }
            } else {
                let centre = ((2 * index + 1) * source).saturating_sub(destination);
                let left = centre / (2 * destination);
                let right = (left + 1).min(source - 1);
                let weight = ((centre % (2 * destination) * 256 + destination) / (2 * destination)) as i32;
                samples.push((left, 256 - weight));
                if weight > 0 {
                    samples.push((right, weight));
                }
            }
        }
        offsets.push(samples.len());
        Self { offsets, samples }
    }

    fn at(&self, index: usize) -> &[(usize, i32)] {
        &self.samples[self.offsets[index]..self.offsets[index + 1]]
    }
}

pub(super) struct Scaler {
    source: (usize, usize),
    output: (usize, usize),
    axes: Option<(Axis, Axis)>,
}

impl Scaler {
    pub(super) fn new(source: (u32, u32), output: (u32, u32)) -> Result<Self> {
        ensure!(
            (1..=16384).contains(&source.0) && (1..=16384).contains(&source.1),
            "invalid BGRA dimensions"
        );
        bytes(output)?;
        let source = (source.0 as usize, source.1 as usize);
        let output = (output.0 as usize, output.1 as usize);
        Ok(Self {
            source,
            output,
            axes: (source != output).then(|| (Axis::new(source.0, output.0), Axis::new(source.1, output.1))),
        })
    }

    pub(super) fn convert(&self, bgra: &[u8], pitch: usize, frame: &mut [u8]) -> Result<()> {
        ensure!(
            pitch >= self.source.0 * 4 && self.source.1 <= bgra.len() / pitch,
            "truncated BGRA readback"
        );
        ensure!(
            frame.len() == self.output.0 * self.output.1 * 3 / 2,
            "invalid NV12 buffer"
        );
        let pixel = |x, y| {
            let offset: usize = y * pitch + x * 4;
            [
                i32::from(bgra[offset]),
                i32::from(bgra[offset + 1]),
                i32::from(bgra[offset + 2]),
            ]
        };
        if let Some((horizontal, vertical)) = &self.axes {
            write(frame, self.output, |x, y| {
                let mut sum = [32768_i32; 3];
                for &(row, wy) in vertical.at(y) {
                    for &(column, wx) in horizontal.at(x) {
                        let [b, g, r] = pixel(column, row);
                        let weight = wx * wy;
                        sum[0] += b * weight;
                        sum[1] += g * weight;
                        sum[2] += r * weight;
                    }
                }
                sum.map(|channel| channel >> 16)
            });
        } else {
            write(frame, self.output, pixel);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_bgra_primaries_and_greys_are_studio_range_bt709() {
        let converter = Scaler::new((2, 2), (2, 2)).unwrap();
        for (pixel, y, uv) in [
            ([0, 0, 0, 255], 16, [128, 128]),
            ([255, 255, 255, 0], 235, [128, 128]),
            ([0, 0, 255, 255], 63, [102, 240]),
            ([0, 255, 0, 255], 173, [42, 26]),
            ([255, 0, 0, 255], 32, [240, 118]),
            ([192, 128, 64, 255], 118, [163, 97]),
        ] {
            let mut frame = [0; 6];
            converter.convert(&pixel.repeat(4), 8, &mut frame).unwrap();
            assert_eq!(frame, [y, y, y, y, uv[0], uv[1]]);
            black(&mut frame);
            assert_eq!(frame, [16, 16, 16, 16, 128, 128]);
        }
    }

    #[test]
    fn padding_is_ignored_and_the_four_pixels_share_chroma() {
        let mut frame = [0; 6];
        let top = [0, 0, 255, 255, 0, 255, 0, 255, 255, 255, 255, 0];
        let bottom = [255, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 0];
        let input = [top, bottom].concat();
        let converter = Scaler::new((2, 2), (2, 2)).unwrap();
        converter.convert(&input, 12, &mut frame).unwrap();
        assert_eq!(frame, [63, 173, 32, 16, 128, 128]);
        assert!(converter.convert(&input, 7, &mut frame).is_err());
        assert!(converter.convert(&input[..20], 12, &mut frame).is_err());
        assert!(converter.convert(&input, 12, &mut frame[..5]).is_err());
    }

    #[test]
    fn box_reduction_preserves_small_details_and_enlargement_interpolates_centres() {
        let grey = |v| [v, v, v, 255];
        let row = [grey(255), grey(0), grey(0), grey(0), grey(0), grey(0), grey(0), grey(0)].concat();
        let mut small = [0; 6];
        Scaler::new((8, 2), (2, 2))
            .unwrap()
            .convert(&row.repeat(2), 32, &mut small)
            .unwrap();
        assert_eq!(small, [71, 16, 71, 16, 128, 128]);
        let mut large = [0; 12];
        let row = [grey(0), grey(255)].concat();
        Scaler::new((2, 2), (4, 2))
            .unwrap()
            .convert(&row.repeat(2), 8, &mut large)
            .unwrap();
        assert_eq!(large, [16, 71, 180, 235, 16, 71, 180, 235, 128, 128, 128, 128]);
    }

    #[test]
    fn nv12_requires_even_bounded_dimensions() {
        assert_eq!(bytes((3840, 2160)).unwrap(), 12_441_600);
        for size in [(0, 0), (3, 2), (2, 7), (4096, 4096), (u32::MAX, u32::MAX)] {
            assert!(bytes(size).is_err());
        }
    }
}
