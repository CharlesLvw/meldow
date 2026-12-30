//! Windows gives a window a button of its own in the taskbar when the window
//! has another application id than its program.
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        Storage::EnhancedStorage::{PKEY_AppUserModel_ID, PKEY_AppUserModel_PreventPinning},
        System::Com::StructuredStorage::PROPVARIANT,
        UI::{
            Shell::{
                DefSubclassProc,
                PropertiesSystem::{IPropertyStore, PSCoerceToCanonicalValue, SHGetPropertyStoreForWindow},
                RemoveWindowSubclass, SetWindowSubclass,
            },
            WindowsAndMessaging::{WM_DESTROY, WM_NCDESTROY},
        },
    },
    core::Result,
};

const SUBCLASS: usize = 0x4f49_5442;

/// For a window of this thread that has not been shown yet. All windows with
/// the same id share one button.
pub(crate) fn own_button(window: HWND, id: &str) -> Result<()> {
    // SAFETY: a live window of this thread. The store copies the values.
    unsafe {
        SetWindowSubclass(window, Some(window_proc), SUBCLASS, 0).ok()?;
        let mut id = PROPVARIANT::from(id);
        PSCoerceToCanonicalValue(&PKEY_AppUserModel_ID, &mut id)?;
        // A pinned button would start Meldow and not this application. Windows
        // ignores the value when it comes after the id.
        set(window, &PROPVARIANT::from(true), &id)
    }
}

unsafe fn set(window: HWND, prevent_pinning: &PROPVARIANT, id: &PROPVARIANT) -> Result<()> {
    // SAFETY: as in `own_button`.
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(window)?;
        store.SetValue(&PKEY_AppUserModel_PreventPinning, prevent_pinning)?;
        store.SetValue(&PKEY_AppUserModel_ID, id)?;
        store.Commit()
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: the window is alive until these messages are over. Only this
    // subclass is removed, and the unchanged message continues down the chain.
    unsafe {
        if message == WM_DESTROY {
            // Windows keeps the memory of values that are still set.
            let empty = PROPVARIANT::default();
            let _ = set(hwnd, &empty, &empty);
        } else if message == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(window_proc), id);
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::{
        Win32::{
            System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx},
            UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, SendMessageW, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
            },
        },
        core::w,
    };

    #[test]
    fn a_window_has_its_id_until_it_is_destroyed() {
        // SAFETY: a hidden window of this thread, destroyed at the end.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let window = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            own_button(window, "app.meldow.window.1").unwrap();
            let values = || {
                let store: IPropertyStore = SHGetPropertyStoreForWindow(window).unwrap();
                [PKEY_AppUserModel_PreventPinning, PKEY_AppUserModel_ID].map(|key| store.GetValue(&key).unwrap())
            };
            let [pinning, id] = values();
            assert!(bool::try_from(&pinning).unwrap());
            assert_eq!(id.to_string(), "app.meldow.window.1");

            // The window itself is still there after this message.
            SendMessageW(window, WM_DESTROY, None, None);
            assert!(values().iter().all(PROPVARIANT::is_empty));
            DestroyWindow(window).unwrap();
        }
    }
}
