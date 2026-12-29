// Measure the decoded, unscaled XRGB bitmap. This does not read desktop pixels.
// Buckets store [total frames, samples, first reference, first B/W,
//                  minimum reference, minimum B/W] in thousandths of a green level.
pub static TRIAL_STRIPES: std::sync::Mutex<[[u64; 6]; 4]> = std::sync::Mutex::new([[0; 6]; 4]);
pub static TRIAL_PAINT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
pub fn trial_stripe(pixels: &[u32], w: usize, h: usize, painted: bool) {
    if (w, h) != (1500, 940) || pixels.len() < w * h {
        return;
    }
    let center = pixels[(h / 2) * w + w / 2];
    let (r, g, b) = ((center >> 16) & 255, (center >> 8) & 255, center & 255);
    let slot = if r > 100 && r > g + 55 && r > b + 55 {
        0
    } else if g > 100 && g > r + 55 && g > b + 55 {
        1
    } else if b > 100 && b > g + 55 && b > r + 55 {
        2
    } else if r > 105 && g > 105 && r > b + 55 && g > b + 55 {
        3
    } else {
        return;
    };
    if painted {
        TRIAL_PAINT[slot].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return;
    }
    let mut counts = TRIAL_STRIPES.lock().unwrap();
    let row = &mut counts[slot];
    row[0] += 1;
    if row[0] % 60 != 1 {
        return;
    }
    row[1] += 1;
    for (k, x) in [110_usize, 310].into_iter().enumerate() {
        let contrast = (804..824)
            .map(|y| {
                let offset = y * w + x + 8;
                let sum: u64 = pixels[offset..offset + 113]
                    .windows(2)
                    .map(|pair| ((pair[0] >> 8) & 255).abs_diff((pair[1] >> 8) & 255) as u64)
                    .sum();
                (sum * 1000 + 56) / 112
            })
            .max()
            .unwrap_or_default();
        if row[1] == 1 {
            row[2 + k] = contrast;
            row[4 + k] = contrast;
        } else {
            row[4 + k] = row[4 + k].min(contrast);
        }
    }
}
