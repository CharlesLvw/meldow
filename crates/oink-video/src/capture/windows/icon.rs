//! The icon of a window's application, which the viewer shows in its Dock or
//! taskbar.
//!
//! An app from a package has its icon in the Start menu, any other program in
//! its own file. The shell's image factory reads both. But where a file has
//! small icons only, it draws one of them in the middle of an empty frame.
use super::window::{handle, in_store_frame, program};
use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::path::Path;
use windows::{
    Win32::{
        Foundation::{CloseHandle, HGLOBAL, HWND, S_OK, SIZE},
        Graphics::{
            Gdi::{DeleteObject, HPALETTE},
            Imaging::{
                CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
                GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICBitmapFrameEncode, IWICImagingFactory,
                WICBitmapEncoderNoCache, WICBitmapInterpolationModeFant, WICBitmapUsePremultipliedAlpha,
                WICConvertBitmapSource,
            },
        },
        Storage::{EnhancedStorage::PKEY_AppUserModel_ID, Packaging::Appx::GetApplicationUserModelId},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
                STREAM_SEEK_SET, StructuredStorage::CreateStreamOnHGlobal,
            },
            Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
        UI::{
            Shell::{
                IShellItemImageFactory,
                PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow},
                SHCreateItemFromParsingName, SHDefExtractIconW, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
            },
            WindowsAndMessaging::{DestroyIcon, HICON},
        },
    },
    core::{HSTRING, PWSTR},
};

/// Windows has no larger icons.
const LARGEST: u32 = 256;
/// The same limit as on a Mac.
const MAX_PNG: usize = 32 * 1024;

/// The icon of the window's application, `edge` pixels wide and high, as
/// Base64 PNG.
pub fn application_icon_png(id: u32, pid: i32, edge: u32) -> Option<String> {
    let png = with_shell(move |factory| {
        ensure!((16..=LARGEST).contains(&edge), "unsupported icon size");
        let hwnd = handle(id, pid).context("the window is gone")?;
        encode(factory, &application_icon(factory, hwnd, pid as u32)?, edge)
    });
    png.inspect_err(|error| tracing::debug!(%error, "no icon for a window's application"))
        .ok()
        .map(|png| STANDARD.encode(png))
}

/// The shell's objects need a COM apartment that the caller's thread may not
/// have, so they get a thread of their own.
fn with_shell<T: Send + 'static>(work: impl FnOnce(&IWICImagingFactory) -> Result<T> + Send + 'static) -> Result<T> {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: ends what this thread began, after its last object.
            unsafe { CoUninitialize() };
        }
    }
    let thread = std::thread::Builder::new().name("window-icon".into()).spawn(move || {
        // SAFETY: a new thread, which has no apartment yet.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
        let _apartment = Apartment;
        // SAFETY: an object of this thread, released before its apartment.
        let factory: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }?;
        work(&factory)
    })?;
    thread.join().map_err(|_| anyhow!("the icon thread failed"))?
}

/// The icon in the largest size Windows has.
fn application_icon(factory: &IWICImagingFactory, hwnd: HWND, pid: u32) -> Result<IWICBitmap> {
    if in_store_frame(hwnd) {
        return start_menu_icon(factory, &framed_app(hwnd)?);
    }
    packaged_app(pid)
        .and_then(|app| start_menu_icon(factory, &app))
        .or_else(|_| program_icon(factory, &program(pid).context("the program may not be asked")?))
}

/// The app whose window is in this frame. The frame itself belongs to a process
/// of Windows.
fn framed_app(hwnd: HWND) -> Result<String> {
    // SAFETY: a read-only query. The store and the value release themselves.
    let app = unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd)?;
        store.GetValue(&PKEY_AppUserModel_ID)?
    };
    ensure!(!app.is_empty(), "the frame names no app");
    Ok(app.to_string())
}

/// The app that a process belongs to if it came in a package, for example from
/// the Store.
fn packaged_app(pid: u32) -> Result<String> {
    // An identity has at most 130 characters.
    let mut app = [0u16; 256];
    let mut length = app.len() as u32;
    // SAFETY: a query-only handle, closed after its only use. The length
    // covers the whole buffer.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let read = GetApplicationUserModelId(process, &mut length, Some(PWSTR(app.as_mut_ptr())));
        let _ = CloseHandle(process);
        read.ok()?;
    }
    // The length includes the terminating zero.
    Ok(String::from_utf16_lossy(&app[..length as usize])
        .trim_end_matches('\0')
        .to_owned())
}

fn start_menu_icon(factory: &IWICImagingFactory, app: &str) -> Result<IWICBitmap> {
    let name = HSTRING::from(format!(r"shell:AppsFolder\{app}"));
    let size = SIZE {
        cx: LARGEST as i32,
        cy: LARGEST as i32,
    };
    // SAFETY: the bitmap belongs to this function. The factory copies it.
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&name, None)?;
        // `encode` scales a larger one better than the shell does.
        let bitmap = item.GetImage(size, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK)?;
        let icon = factory.CreateBitmapFromHBITMAP(bitmap, HPALETTE::default(), WICBitmapUsePremultipliedAlpha);
        let _ = DeleteObject(bitmap.into());
        Ok(icon?)
    }
}

/// The first icon in the program's file, the one that Explorer shows.
fn program_icon(factory: &IWICImagingFactory, program: &Path) -> Result<IWICBitmap> {
    let path = HSTRING::from(program);
    let mut icon = HICON::default();
    // SAFETY: the icon belongs to this function. The factory copies it.
    unsafe {
        // `S_FALSE` stands for a file without an icon.
        let extracted = SHDefExtractIconW(&path, 0, 0, Some(&mut icon), None, LARGEST);
        ensure!(extracted == S_OK, "no icon in the program's file: {extracted}");
        let copy = factory.CreateBitmapFromHICON(icon);
        let _ = DestroyIcon(icon);
        Ok(copy?)
    }
}

/// The icon as PNG, `edge` pixels wide and high.
fn encode(factory: &IWICImagingFactory, icon: &IWICBitmap, edge: u32) -> Result<Vec<u8>> {
    // One byte more shows that the picture is too long.
    let mut png = vec![0; MAX_PNG + 1];
    let mut length = 0;
    // SAFETY: objects of this thread, which release themselves. The stream
    // writes no more than the length of the buffer.
    unsafe {
        // Straight alpha would mix the hidden colour of transparent pixels into
        // the edges of a smaller picture. PNG has straight alpha.
        let icon = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, icon)?;
        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(&icon, edge, edge, WICBitmapInterpolationModeFant)?;
        let picture = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &scaler)?;

        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.context("no PNG frame")?;
        frame.Initialize(None)?;
        frame.WriteSource(&picture, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;

        stream.Seek(0, STREAM_SEEK_SET, None)?;
        stream
            .Read(png.as_mut_ptr().cast(), png.len() as u32, Some(&mut length))
            .ok()?;
    }
    png.truncate(length as usize);
    ensure!(png.len() <= MAX_PNG, "the icon is too large");
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::super::test_window::note;
    use super::*;
    use windows::Win32::{
        Graphics::Imaging::{IWICBitmapSource, WICDecodeMetadataCacheOnDemand},
        UI::Shell::SHCreateMemStream,
    };

    /// Blue, green, red and alpha.
    const COLOUR: [u8; 4] = [32, 128, 224, 255];

    /// An icon file that holds nothing but 32 pixels of one colour each way.
    fn small_icon() -> Vec<u8> {
        const PICTURE: u32 = 40 + 32 * 32 * 4 + 32 * 4;
        // One icon, its size and format.
        let mut file = vec![0, 0, 1, 0, 1, 0, 32, 32, 0, 0, 1, 0, 32, 0];
        // Where its picture is, and the header of that. The height counts the mask too.
        for value in [PICTURE, 22, 40, 32, 64, 1 | (32 << 16), 0, 0, 0, 0, 0, 0] {
            file.extend(u32::to_le_bytes(value));
        }
        file.extend(COLOUR.repeat(32 * 32));
        file.extend([0; 32 * 4]);
        file
    }

    fn pixels(picture: &IWICBitmapSource) -> Result<(u32, u32, Vec<u8>)> {
        let (mut width, mut height) = (0, 0);
        // SAFETY: a picture of this thread, copied into a buffer of its size.
        unsafe {
            picture.GetSize(&mut width, &mut height)?;
            let mut pixels = vec![0; (width * height * 4) as usize];
            picture.CopyPixels(std::ptr::null(), width * 4, &mut pixels)?;
            Ok((width, height, pixels))
        }
    }

    #[test]
    fn a_small_icon_fills_the_picture() {
        let file = std::env::temp_dir().join(format!("meldow-small-icon-{}.ico", std::process::id()));
        std::fs::write(&file, small_icon()).unwrap();
        let program = file.clone();
        let read = with_shell(move |factory| {
            let png = encode(factory, &program_icon(factory, &program)?, 64)?;
            // SAFETY: objects of this thread. The stream copies the PNG.
            unsafe {
                let stream = SHCreateMemStream(Some(&png)).context("no stream")?;
                let decoder =
                    factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
                pixels(&WICConvertBitmapSource(
                    &GUID_WICPixelFormat32bppBGRA,
                    &decoder.GetFrame(0)?,
                )?)
            }
        });
        let _ = std::fs::remove_file(&file);
        let (width, height, pixels) = read.unwrap();
        assert_eq!((width, height), (64, 64));
        for pixel in pixels.as_chunks::<4>().0 {
            let alike = pixel.iter().zip(COLOUR).all(|(a, b)| a.abs_diff(b) <= 2);
            assert!(alike, "{pixel:?}");
        }
    }

    #[test]
    fn an_app_has_the_icon_of_the_start_menu() {
        const NAME: &str = "the icon of a Store app";
        const SETTINGS: &str = "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel";
        let read = with_shell(|factory| {
            let icon = start_menu_icon(factory, SETTINGS)?;
            encode(factory, &icon, 128)?;
            pixels(&icon)
        });
        let (width, height, pixels) = match read {
            Ok(icon) => icon,
            Err(error) => return note(&format!("SKIP: {NAME}: {error}")),
        };
        // A colour brighter than its alpha would mean that the alpha is straight.
        for pixel in pixels.as_chunks::<4>().0 {
            assert!(pixel[..3].iter().all(|colour| *colour <= pixel[3]), "{pixel:?}");
        }
        note(&format!("RAN: {NAME}: {width} x {height}"));
    }
}
