//! Desktop icons follow light/dark mode. Tray indicators also use the accent.
use oink_agent::config::{ThemeAccent, ThemeMode};
use resvg::{tiny_skia, usvg};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Appearance {
    pub dark: bool,
    pub accent: [u8; 3],
}

impl Appearance {
    pub fn resolve(mode: ThemeMode, accent: &ThemeAccent, system_dark: bool) -> Self {
        Self {
            dark: mode == ThemeMode::Dark || (mode == ThemeMode::System && system_dark),
            accent: accent.resolved(mode, system_dark).rgb(),
        }
    }
}

pub(crate) fn render_windows(dark: bool, size: u32) -> Result<tiny_skia::Pixmap, String> {
    let source = if dark {
        include_str!("../icons/appicon-windows-dark.svg")
    } else {
        include_str!("../icons/appicon-windows.svg")
    };
    render_svg(source, size)
}

/// What a window shows as its icon, or a Mac's Dock for a whole process.
#[derive(PartialEq)]
pub(crate) enum Picture {
    Meldow,
    ExtendedDisplay,
    /// An application on another computer. Its icon is the Base64 text of a PNG.
    Application(std::sync::Arc<str>),
}

/// The icon in the title bar, `small` pixels wide, and the one in the taskbar.
#[cfg(any(windows, test))]
pub(crate) fn render_window(picture: &Picture, dark: bool, small: u32) -> Result<[tiny_skia::Pixmap; 2], String> {
    // Retain a 256px big icon so taskbar/Alt-Tab previews can downsample
    // without magnifying a 32px image.
    const BIG: u32 = 256;
    match picture {
        Picture::Meldow => Ok([render_windows(dark, small)?, render_windows(dark, BIG)?]),
        Picture::ExtendedDisplay => {
            let source = if dark {
                include_str!("../icons/display-windows-dark.svg")
            } else {
                include_str!("../icons/display-windows.svg")
            };
            Ok([render_svg(source, small)?, render_svg(source, BIG)?])
        }
        Picture::Application(icon) => {
            let icon = foreign_icon(icon)?;
            Ok([scale_down(icon.clone(), small)?, mark(icon, dark)?])
        }
    }
}

/// The icon in a Mac's Dock for an application on another computer, as a PNG.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn render_dock(icon: &str, dark: bool) -> Result<Vec<u8>, String> {
    let icon = with_margin(foreign_icon(icon)?)?;
    mark(icon, dark)?.encode_png().map_err(|e| e.to_string())
}

/// Icons on a Mac leave about a tenth free on each side. One that fills its
/// square, as many do on Windows, would look too large beside them.
#[cfg(any(target_os = "macos", test))]
fn with_margin(icon: tiny_skia::Pixmap) -> Result<tiny_skia::Pixmap, String> {
    let edge = icon.width();
    let border = |at: u32| !(edge / 16..edge - edge / 16).contains(&at);
    let mut opaque = icon.pixels().iter().zip(0..).filter(|(pixel, _)| pixel.alpha() >= 128);
    if !opaque.any(|(_, at)| border(at % edge) || border(at / edge)) {
        return Ok(icon);
    }
    let icon = scale_down(icon, edge * 4 / 5)?;
    let margin = (edge - icon.width()) as i32 / 2;
    let mut framed = tiny_skia::Pixmap::new(edge, edge).ok_or("invalid icon dimensions")?;
    framed.draw_pixmap(
        margin,
        margin,
        icon.as_ref(),
        &tiny_skia::PixmapPaint::default(),
        tiny_skia::Transform::identity(),
        None,
    );
    Ok(framed)
}

/// Another computer sent this picture. Its size is read before the decoder
/// reserves memory for it.
fn foreign_icon(icon: &str) -> Result<tiny_skia::Pixmap, String> {
    use base64::Engine;
    let png = base64::engine::general_purpose::STANDARD
        .decode(icon)
        .map_err(|e| e.to_string())?;
    // A PNG begins with its width and height, or the decoder refuses it.
    let [width, height] = [16_usize, 20].map(|at| {
        let bytes = png.get(at..at + 4)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?))
    });
    if width != height || width.is_none_or(|edge| edge > 256) {
        return Err("unusable icon dimensions".into());
    }
    tiny_skia::Pixmap::decode_png(&png).map_err(|e| e.to_string())
}

/// Goes down in halves. A single large step skips most pixels, and fine detail
/// becomes noise.
fn scale_down(mut image: tiny_skia::Pixmap, size: u32) -> Result<tiny_skia::Pixmap, String> {
    while image.width() > size {
        let edge = size.max(image.width() / 2);
        let scale = edge as f32 / image.width() as f32;
        let paint = tiny_skia::PixmapPaint {
            quality: tiny_skia::FilterQuality::Bilinear,
            ..Default::default()
        };
        let mut smaller = tiny_skia::Pixmap::new(edge, edge).ok_or("invalid icon dimensions")?;
        smaller.draw_pixmap(
            0,
            0,
            image.as_ref(),
            &paint,
            tiny_skia::Transform::from_scale(scale, scale),
            None,
        );
        image = smaller;
    }
    Ok(image)
}

/// Meldow's icon on the corner, with a clear ring around it, tells the window
/// from those of the same application on this computer.
fn mark(mut icon: tiny_skia::Pixmap, dark: bool) -> Result<tiny_skia::Pixmap, String> {
    let size = icon.width() * 45 / 100;
    let ring = (icon.width() / 32).max(1);
    let clear = tiny_skia::PixmapPaint {
        blend_mode: tiny_skia::BlendMode::DestinationOut,
        ..Default::default()
    };
    for (size, beyond, paint) in [
        (size + 2 * ring, ring, clear),
        (size, 0, tiny_skia::PixmapPaint::default()),
    ] {
        let at = (icon.width() + beyond - size) as i32;
        let meldow = render_windows(dark, size)?;
        icon.draw_pixmap(at, at, meldow.as_ref(), &paint, tiny_skia::Transform::identity(), None);
    }
    Ok(icon)
}

#[cfg(any(windows, test))]
pub(crate) fn render_tray(
    look: oink_agent::tray::TrayLook,
    appearance: Appearance,
    size: u32,
) -> Result<tiny_skia::Pixmap, String> {
    let svg = oink_agent::tray::svg(
        look,
        oink_agent::tray::TrayPaint::Windows {
            dark: appearance.dark,
            accent: appearance.accent,
        },
    );
    render_svg(&svg, size)
}

fn render_svg(svg: &str, size: u32) -> Result<tiny_skia::Pixmap, String> {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).map_err(|e| e.to_string())?;
    let mut pixels = tiny_skia::Pixmap::new(size, size).ok_or("invalid icon dimensions")?;
    let scale = size as f32 / tree.size().width();
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixels.as_mut(),
    );
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oink_agent::config::ThemeColor;

    #[test]
    fn native_tray_render_uses_shared_designer_artwork() {
        use oink_agent::tray::{TrayLook, TrayState};
        let solid = render_tray(
            TrayLook {
                state: TrayState::Cursor,
                solid: true,
            },
            Appearance {
                dark: false,
                accent: [237, 90, 52],
            },
            32,
        )
        .unwrap();
        let hollow = render_tray(
            TrayLook::default(),
            Appearance {
                dark: false,
                accent: [237, 90, 52],
            },
            32,
        )
        .unwrap();
        assert_ne!(solid.data(), hollow.data());
        let paused = render_tray(
            TrayLook {
                state: TrayState::Paused,
                solid: false,
            },
            Appearance {
                dark: false,
                accent: [237, 90, 52],
            },
            32,
        )
        .unwrap();
        assert_ne!(paused.data(), hollow.data());
    }

    #[test]
    fn both_desktop_icons_keep_the_window_controls_and_contrasting_panels() {
        for dark in [false, true] {
            let mac = if dark {
                include_str!("../icons/appicon-macos-dark.svg")
            } else {
                include_str!("../icons/appicon-macos.svg")
            };
            for (image, controls) in [
                (render_svg(mac, 256).unwrap(), [(71, 95), (88, 95), (105, 95)]),
                (render_windows(dark, 256).unwrap(), [(61, 90), (81, 90), (101, 90)]),
            ] {
                for ((x, y), rgb) in controls
                    .into_iter()
                    .zip([[255, 101, 91], [255, 189, 57], [56, 207, 112]])
                {
                    let pixel = image.pixel(x, y).unwrap().demultiply();
                    assert_eq!([pixel.red(), pixel.green(), pixel.blue()], rgb);
                }
                let brightness = |x, y| {
                    let p = image.pixel(x, y).unwrap().demultiply();
                    assert_eq!(p.alpha(), 255);
                    (i32::from(p.red()) + i32::from(p.green()) + i32::from(p.blue())) / 3
                };
                let gap = brightness(128, 128);
                for panel in [brightness(82, 128), brightness(175, 143)] {
                    assert!(if dark { panel - gap > 95 } else { gap - panel > 95 });
                }
                assert_eq!(image.pixel(0, 0).unwrap().alpha(), 0);
            }
        }
    }

    #[test]
    fn taskbar_sizes_keep_the_same_silhouette_in_both_appearances() {
        for size in [16, 24, 32, 48, 256] {
            let a = render_windows(false, size).unwrap();
            let b = render_windows(true, size).unwrap();
            assert_eq!(a.width(), size);
            assert_eq!(a.height(), size);
            assert_ne!(a.data(), b.data());
            // Light and dark rims use different highlights on the same translucent edge.
            for (light, dark) in a.pixels().iter().zip(b.pixels()) {
                assert_eq!(light.alpha() == 0, dark.alpha() == 0);
                assert_eq!(light.alpha() == 255, dark.alpha() == 255);
            }
        }
    }

    fn base64_png(image: &tiny_skia::Pixmap) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(image.encode_png().unwrap())
    }

    #[test]
    fn the_extended_display_has_its_own_icon_in_both_appearances() {
        let render = |picture, dark| render_window(&picture, dark, 16).unwrap();
        let light = render(Picture::ExtendedDisplay, false);
        let dark = render(Picture::ExtendedDisplay, true);
        let meldow = render(Picture::Meldow, false);
        for (at, size) in [16, 256].into_iter().enumerate() {
            assert_eq!((light[at].width(), light[at].height()), (size, size));
            assert_ne!(light[at].data(), dark[at].data());
            assert_ne!(light[at].data(), meldow[at].data());
        }
    }

    #[test]
    fn meldows_mark_covers_the_corner_of_the_large_application_icon_alone() {
        let mut image = tiny_skia::Pixmap::new(128, 128).unwrap();
        image.fill(tiny_skia::Color::from_rgba8(200, 0, 0, 255));
        let picture = Picture::Application(base64_png(&image).into());
        let [small, large] = render_window(&picture, false, 16).unwrap();
        assert_eq!((small.width(), large.width()), (16, 128));

        let red = |image: &tiny_skia::Pixmap, x, y| {
            let pixel = image.pixel(x, y).unwrap();
            pixel.alpha() == 255 && pixel.red() > 190 && pixel.green() < 10
        };
        assert!(red(&small, 0, 0) && red(&small, 15, 15));
        // The mark takes 57 pixels, the ring around it four.
        assert!(red(&large, 0, 0) && red(&large, 65, 99) && red(&large, 99, 65));
        for (x, y) in [(69, 99), (99, 69)] {
            assert_eq!(large.pixel(x, y).unwrap().alpha(), 0, "{x} {y}");
        }
        for (x, y) in [(75, 99), (99, 75), (99, 99), (124, 99)] {
            let pixel = large.pixel(x, y).unwrap();
            assert!(pixel.alpha() == 255 && !red(&large, x, y), "{x} {y}");
        }
    }

    #[test]
    fn an_icon_that_fills_its_square_gets_a_margin_in_the_dock() {
        let dock = |icon: &tiny_skia::Pixmap| {
            let png = render_dock(&base64_png(icon), false).unwrap();
            tiny_skia::Pixmap::decode_png(&png).unwrap()
        };
        let alpha = |image: &tiny_skia::Pixmap, x, y| image.pixel(x, y).unwrap().alpha();
        let mut icon = tiny_skia::Pixmap::new(100, 100).unwrap();
        icon.fill(tiny_skia::Color::from_rgba8(200, 0, 0, 255));
        let framed = dock(&icon);
        assert_eq!((framed.width(), framed.height()), (100, 100));
        for (at, seen) in [(8, 0), (12, 255)] {
            assert_eq!((alpha(&framed, at, 40), alpha(&framed, 40, at)), (seen, seen));
        }
        assert_eq!((alpha(&framed, 88, 20), alpha(&framed, 92, 20)), (255, 0));
        // Meldow's mark lies on the corner of the whole square.
        assert_eq!(alpha(&framed, 95, 80), 255);

        // One with a margin of its own keeps its size. A faint shadow does not count.
        for (at, pixel) in icon.pixels_mut().iter_mut().enumerate() {
            if !(8..92).contains(&(at % 100)) || !(8..92).contains(&(at / 100)) {
                *pixel = tiny_skia::PremultipliedColorU8::from_rgba(0, 0, 0, 60).unwrap();
            }
        }
        let kept = dock(&icon);
        for (at, seen) in [(7, 60), (8, 255)] {
            assert_eq!((alpha(&kept, at, 40), alpha(&kept, 40, at)), (seen, seen));
        }
    }

    #[test]
    fn fine_detail_averages_out_in_a_small_icon() {
        let mut stripes = tiny_skia::Pixmap::new(128, 128).unwrap();
        for (at, pixel) in stripes.pixels_mut().iter_mut().enumerate() {
            let shade = if at % 2 == 0 { 0 } else { 255 };
            *pixel = tiny_skia::PremultipliedColorU8::from_rgba(shade, shade, shade, 255).unwrap();
        }
        let small = scale_down(stripes, 24).unwrap();
        assert_eq!(small.width(), 24);
        assert!(small.pixels().iter().all(|pixel| (120..=136).contains(&pixel.red())));
    }

    #[test]
    fn unusable_pictures_from_another_computer_are_refused() {
        let png = |width, height| base64_png(&tiny_skia::Pixmap::new(width, height).unwrap());
        assert_eq!(foreign_icon(&png(256, 256)).unwrap().width(), 256);
        let whole = png(64, 64);
        let half = whole[..whole.len() / 8 * 4].to_owned();
        for icon in [png(257, 257), png(64, 32), half, "no picture".into(), String::new()] {
            assert!(foreign_icon(&icon).is_err(), "{icon}");
        }
    }

    #[test]
    fn effective_mode_selects_the_matching_accent_including_system_changes() {
        let pair = ThemeAccent {
            light: ThemeColor::try_from("#12ABCD".to_owned()).unwrap(),
            dark: ThemeColor::try_from("#EF4591".to_owned()).unwrap(),
        };
        for (mode, system, dark) in [
            (ThemeMode::Light, true, false),
            (ThemeMode::Dark, false, true),
            (ThemeMode::System, false, false),
            (ThemeMode::System, true, true),
        ] {
            let appearance = Appearance::resolve(mode, &pair, system);
            assert_eq!(appearance.dark, dark);
            assert_eq!(appearance.accent, if dark { pair.dark.rgb() } else { pair.light.rgb() });
        }
    }
}
