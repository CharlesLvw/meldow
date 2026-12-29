// Test-only counters. Colour IDs come from the four synthetic cards. No
// desktop pixels, machine details or frame contents are recorded.
pub static TRIAL_STRIPES: std::sync::Mutex<[[u64; 6]; 4]> = std::sync::Mutex::new([[0; 6]; 4]);
pub static TRIAL_PAINT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn trial_slot(center: u32) -> Option<usize> {
    let (r, g, b) = ((center >> 16) & 255, (center >> 8) & 255, center & 255);
    if r > 100 && r > g + 55 && r > b + 55 {
        Some(0)
    } else if g > 100 && g > r + 55 && g > b + 55 {
        Some(1)
    } else if b > 100 && b > g + 55 && b > r + 55 {
        Some(2)
    } else if r > 105 && g > 105 && r > b + 55 && g > b + 55 {
        Some(3)
    } else {
        None
    }
}

pub fn trial_painted(pixels: &[u32], w: usize, h: usize) {
    if let Some(slot) = trial_slot(pixels[h / 2 * w + w / 2]) {
        TRIAL_PAINT[slot].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

// Sample in original image coordinates before minification. Convert only
// the measured pixels with the same matrix as the 1:1 renderer.
pub fn trial_nv12(y: &[u8], uv: &[u8], stride: usize, w: usize, h: usize) {
    if (w, h) != (1500, 940) {
        return;
    }
    let read = |x: usize, row: usize| {
        let base = row / 2 * stride;
        nv12::xrgb(
            y[row * stride + x].into(),
            uv[base + (x & !1)].into(),
            uv[base + (x | 1)].into(),
        )
    };
    let Some(slot) = trial_slot(read(w / 2, h / 2)) else {
        return;
    };
    let mut counts = TRIAL_STRIPES.lock().unwrap();
    let row = &mut counts[slot];
    row[0] += 1;
    if row[0] % 60 != 1 {
        return;
    }
    row[1] += 1;
    for (k, left) in [110_usize, 310].into_iter().enumerate() {
        let contrast = (804..824)
            .map(|y| {
                let green = |x| (read(x, y) >> 8) & 255;
                let sum: u64 = (left + 8..left + 120)
                    .map(|x| u64::from(green(x).abs_diff(green(x + 1))))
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
