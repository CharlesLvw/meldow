//! Settings for one SDR display. Every refresh rate is an explicit mode so
//! the driver's global rate expansion cannot exceed its registration budget.

use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
}

/// The driver can revert to the first entry on a topology change. Always
/// lead with 1080p60, regardless of the preferred size of the last viewer.
pub fn modes() -> Vec<Mode> {
    const SIZES: &[(u32, u32)] = &[
        (1920, 1080),
        (960, 600),
        (1024, 768),
        (1152, 720),
        (1280, 720),
        (1280, 800),
        (1280, 832),
        (1366, 768),
        (1440, 900),
        (1440, 932),
        (1512, 982),
        (1536, 864),
        (1600, 900),
        (1600, 1000),
        (1680, 1050),
        (1920, 1200),
        (1920, 1280),
        (2048, 1152),
        (2240, 1260),
        (2304, 1440),
        (2560, 1080),
        (2560, 1440),
        (2560, 1600),
        (2560, 1664),
        (2736, 1824),
        (2880, 1620),
        (2880, 1800),
        (2880, 1864),
        (3008, 1692),
        (3024, 1890),
        (3024, 1964),
        (3072, 1920),
        (3200, 1800),
        (3200, 2000),
        (3440, 1440),
        (3456, 2160),
        (3456, 2234),
        (3840, 2160),
    ];
    let mut modes = Vec::with_capacity(84);
    for &(width, height) in SIZES {
        // Match DisplayMode::video_fps in oink-foundation (H.264 level 5.2).
        let blocks = width.div_ceil(16) * height.div_ceil(16);
        for hz in [60, 120, 144] {
            if blocks * hz <= 2_073_600 {
                modes.push(Mode { width, height, hz });
            }
        }
    }
    modes
}

fn friendly_name(gpu: Option<&str>) -> String {
    let name = gpu
        .filter(|s| !s.trim().is_empty() && !s.contains(['\u{fffe}', '\u{ffff}']) && !s.chars().any(char::is_control))
        .unwrap_or("default");
    name.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn settings_xml(gpu: Option<&str>) -> String {
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <vdd_settings><monitors><count>1</count></monitors>\n\
         <gpu><friendlyname>{}</friendlyname></gpu>\n<resolutions>\n",
        friendly_name(gpu)
    );
    for Mode { width, height, hz } in modes() {
        writeln!(
            xml,
            "<resolution><width>{width}</width><height>{height}</height><refresh_rate>{hz}</refresh_rate></resolution>"
        )
        .expect("writing to a String");
    }
    xml.push_str(
        "</resolutions>\n\
         <logging><SendLogsThroughPipe>false</SendLogsThroughPipe><logging>false</logging><debuglogging>false</debuglogging></logging>\n\
         <colour><SDR10bit>false</SDR10bit><HDRPlus>false</HDRPlus><ColourFormat>RGB</ColourFormat></colour>\n\
         <cursor><HardwareCursor>true</HardwareCursor><AlphaCursorSupport>true</AlphaCursorSupport></cursor>\n\
         <edid><CustomEdid>false</CustomEdid><CustomDisplayId>false</CustomDisplayId></edid>\n\
         </vdd_settings>\n",
    );
    xml
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn each_size_has_a_safe_rate_and_all_modes_fit_the_driver_and_encoder() {
        let list = modes();
        assert_eq!(
            list[0],
            Mode {
                width: 1920,
                height: 1080,
                hz: 60
            }
        );
        assert!(list.len() <= 84);
        assert_eq!(list.iter().collect::<HashSet<_>>().len(), list.len());
        for &mode in &list {
            let Mode { width, height, hz } = mode;
            assert!(width.is_multiple_of(2) && height.is_multiple_of(2));
            assert!(width * height <= 3840 * 2160);
            assert!(width.div_ceil(16) * height.div_ceil(16) * hz <= 2_073_600);
            assert!(list.contains(&Mode { hz: 60, ..mode }));
        }
        for (width, height, hz) in [
            (1600, 900, 120),
            (2560, 1440, 144),
            (2560, 1664, 120),
            (3024, 1964, 60),
            (3456, 2234, 60),
            (3840, 2160, 60),
        ] {
            assert!(list.contains(&Mode { width, height, hz }));
        }
    }

    #[test]
    fn settings_register_only_the_explicit_modes_and_one_display() {
        let xml = settings_xml(None);
        assert_eq!(xml.matches("<count>1</count>").count(), 1);
        assert_eq!(xml.matches("<resolution>").count(), modes().len());
        assert_eq!(xml.matches("<refresh_rate>").count(), modes().len());
        assert!(!xml.contains("<g_refresh_rate>"));
        assert!(xml.contains("<friendlyname>default</friendlyname>"));
        assert!(xml.contains("<HardwareCursor>true</HardwareCursor>"));
    }

    #[test]
    fn adapter_names_are_xml_text_and_invalid_names_use_the_default() {
        let xml = settings_xml(Some("图形 & <adapter> \"1\" '2'"));
        assert!(xml.contains("<friendlyname>图形 &amp; &lt;adapter&gt; &quot;1&quot; &apos;2&apos;</friendlyname>"));
        for name in ["", "  ", "name\0", "bad\u{fffe}"] {
            assert_eq!(settings_xml(Some(name)), settings_xml(None));
        }
    }
}
