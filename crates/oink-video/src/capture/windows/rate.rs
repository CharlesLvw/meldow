//! Keep these limits and the full bitrate in sync with native/capture.m.
use oink_foundation::window_share::{MAX_VIDEO, MAX_VIDEO_EDGE, MAX_VIDEO_FPS};

pub(super) fn capped_fps((width, height): (u32, u32), rate: u32) -> Option<u32> {
    if !(30..=MAX_VIDEO_FPS).contains(&rate)
        || !(2..=MAX_VIDEO_EDGE).contains(&width)
        || !(2..=MAX_VIDEO_EDGE).contains(&height)
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
        || width * height > MAX_VIDEO.0 * MAX_VIDEO.1
    {
        return None;
    }
    let blocks = width.div_ceil(16) * height.div_ceil(16);
    (blocks <= 36_864 && blocks * 60 <= 2_073_600).then(|| rate.min(2_073_600 / blocks))
}

pub(super) fn bitrate((width, height): (u32, u32), fps: u32, percent: u32) -> u32 {
    // The same half-weight for inter frames beyond 60 Hz as VideoToolbox.
    let weighted_twice = fps + fps.min(60);
    let ceiling = (45_000_000 + fps.saturating_sub(60) * 250_000).min(60_000_000);
    let full = (width * height * weighted_twice / 16).clamp(6_000_000, ceiling);
    (u64::from(full) * u64::from(percent) / 100) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    unsafe extern "C" {
        fn oink_video_bitrate(width: u32, height: u32, percent: u32, fps: u32) -> i64;
    }

    #[test]
    fn both_encoders_use_the_same_limits_and_bit_budget() {
        for (size, fps, percent, expected) in [
            ((640, 360), 30, 50, 3_000_000),
            ((1280, 720), 60, 100, 6_912_000),
            ((1920, 1080), 60, 100, 15_552_000),
            ((1920, 1080), 120, 75, 17_496_000),
            ((2560, 1440), 144, 100, 47_001_600),
            ((3840, 2160), 60, 100, 45_000_000),
            ((1920, 1080), 240, 100, 38_880_000),
        ] {
            assert_eq!(bitrate(size, fps, percent), expected);
            #[cfg(target_os = "macos")]
            {
                // SAFETY: pure arithmetic in the linked native encoder.
                let native = unsafe { oink_video_bitrate(size.0, size.1, percent, fps) };
                assert_eq!(i64::from(expected), native);
            }
        }
        assert_eq!(capped_fps((3840, 2160), 240), Some(64));
        assert_eq!(capped_fps((1920, 1080), 240), Some(240));
        assert_eq!(capped_fps((4096, 4096), 60), None);
        assert_eq!(capped_fps((640, 479), 60), None);
        assert_eq!(capped_fps((0, 0), 60), None);
        assert_eq!(capped_fps((640, 480), 241), None);
    }
}
