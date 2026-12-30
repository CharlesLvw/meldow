//! A software device with handle lifetime. Only PnP's creation callback
//! supplies the identity used to select the adapter and its monitor.
use super::receipt;
use anyhow::{Context, Result, ensure};
use std::{ffi::c_void, sync::mpsc, time::Duration};
use windows::{
    Win32::Devices::{
        DeviceAndDriverInstallation::{
            CM_Get_DevNode_Status, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS, DN_HAS_PROBLEM, DN_STARTED,
        },
        Enumeration::Pnp::{
            HSWDEVICE, SW_DEVICE_CREATE_INFO, SWDeviceCapabilitiesDriverRequired, SWDeviceCapabilitiesRemovable,
            SWDeviceCapabilitiesSilentInstall, SWDeviceLifetimeHandle, SwDeviceClose, SwDeviceCreate,
            SwDeviceGetLifetime,
        },
    },
    core::{HRESULT, PCWSTR, w},
};

type Completion = mpsc::SyncSender<(HRESULT, String)>;

unsafe extern "system" fn created(_: HSWDEVICE, result: HRESULT, context: *const c_void, name: PCWSTR) {
    // SAFETY: Monitor owns the boxed sender until SwDeviceClose returns.
    // The system supplies an optional, terminated string valid for this callback.
    let sender = unsafe { &*context.cast::<Completion>() };
    let instance = if result.is_ok() && !name.is_null() {
        // SAFETY: the successful callback owns this borrowed device instance ID.
        unsafe { name.to_string() }.unwrap_or_default()
    } else {
        String::new()
    };
    let _ = sender.try_send((result, instance));
}

pub(super) struct Monitor {
    device: HSWDEVICE,
    _completion: Box<Completion>,
    instance: String,
}

impl Monitor {
    pub(super) fn create() -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        let sender: Box<Completion> = Box::new(tx);
        let info = SW_DEVICE_CREATE_INFO {
            cbSize: size_of::<SW_DEVICE_CREATE_INFO>() as u32,
            pszInstanceId: w!("MttVDD"),
            pszzHardwareIds: w!("MttVDD\0Root\\MttVDD\0"),
            pszzCompatibleIds: w!("MttVDD\0"),
            pszDeviceDescription: w!("Meldow Test extended display"),
            CapabilityFlags: (SWDeviceCapabilitiesRemovable.0
                | SWDeviceCapabilitiesSilentInstall.0
                | SWDeviceCapabilitiesDriverRequired.0) as u32,
            ..Default::default()
        };
        // SAFETY: strings are static and both multi-strings end in two NULs.
        // The boxed callback target stays at its address until PnP is finished.
        let handle = unsafe {
            SwDeviceCreate(
                w!("MeldowTestDisplay"),
                w!("HTREE\\ROOT\\0"),
                &info,
                None,
                Some(created),
                Some(std::ptr::from_ref(sender.as_ref()).cast()),
            )?
        };
        let mut monitor = Self {
            device: handle,
            _completion: sender,
            instance: String::new(),
        };
        let (result, instance) = rx
            .recv_timeout(Duration::from_secs(4))
            .context("software device enumeration timed out")?;
        result.ok()?;
        // SAFETY: this handle is owned by the live monitor and is still open.
        let lifetime = unsafe { SwDeviceGetLifetime(handle)? };
        ensure!(
            lifetime == SWDeviceLifetimeHandle,
            "persistent displays are not supported"
        );
        ensure!(
            receipt::owned_instance(&instance),
            "unexpected software display identity"
        );
        monitor.instance = instance;
        Ok(monitor)
    }

    pub(super) fn instance(&self) -> &str {
        &self.instance
    }

    pub(super) fn present(&self) -> bool {
        let id: Vec<_> = self.instance.encode_utf16().chain([0]).collect();
        let mut node = 0;
        let mut flags = Default::default();
        let mut problem = Default::default();
        // SAFETY: all outputs are writable locals. Query only the instance
        // returned by this monitor's own creation callback.
        unsafe {
            CM_Locate_DevNodeW(&mut node, PCWSTR(id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) == CR_SUCCESS
                && CM_Get_DevNode_Status(&mut flags, &mut problem, node, 0) == CR_SUCCESS
                && flags.contains(DN_STARTED)
                && !flags.contains(DN_HAS_PROBLEM)
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        // SAFETY: this is the sole device handle. SwDeviceClose prevents
        // further callbacks before the boxed sender can be dropped.
        unsafe { SwDeviceClose(self.device) };
    }
}
