//! Check the native architecture and display topology on the interactive
//! desktop. The hardware pass is independent of installing a display driver.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hardware {
    pub supported: bool,
    /// The vendor driver accepts a friendly name. None selects its default.
    pub gpu: Option<String>,
    /// Local first-use confirmation key. Never persist display or adapter names.
    pub fingerprint: String,
}

#[cfg(any(windows, test))]
struct Adapter {
    luid: (i32, u32),
    name: String,
    model: [u32; 4],
    driver: i64,
    software: bool,
    leased_display: bool,
}

#[cfg(any(windows, test))]
impl Adapter {
    fn physical(&self) -> bool {
        !self.software && !self.leased_display
    }
}

#[cfg(any(windows, test))]
fn assess(
    native_x64: bool,
    embedded: bool,
    primary: Option<(i32, u32)>,
    adapters: &[Adapter],
    version: &str,
) -> Hardware {
    use sha2::{Digest, Sha256};

    let mut chips = Vec::new();
    let mut selected = None;
    for adapter in adapters.iter().filter(|adapter| adapter.physical()) {
        chips.push((adapter.model, adapter.driver));
        if primary == Some(adapter.luid) && !adapter.name.is_empty() {
            selected = Some(adapter.name.clone());
        }
    }
    let multiple = chips.len() > 1;
    let supported = native_x64 && !(embedded && multiple);

    // Driver enumeration order and adapter LUIDs can change between boots.
    // Keep duplicate models so adding a second identical GPU counts as a change.
    chips.sort_unstable();
    let mut digest = Sha256::new();
    digest.update(version.as_bytes());
    digest.update([0]);
    for (model, driver) in chips {
        for field in model {
            digest.update(field.to_le_bytes());
        }
        digest.update(driver.to_le_bytes());
    }
    if multiple && let Some(name) = &selected {
        digest.update(name.as_bytes());
    }
    Hardware {
        supported,
        gpu: if multiple && supported { selected } else { None },
        fingerprint: format!("{:x}", digest.finalize()),
    }
}

#[cfg(not(windows))]
pub fn hardware() -> anyhow::Result<Hardware> {
    Ok(Hardware {
        supported: false,
        gpu: None,
        fingerprint: String::new(),
    })
}

#[cfg(windows)]
pub use native::hardware;

#[cfg(windows)]
mod native {
    use super::{Adapter, Hardware, assess};
    use crate::DRIVER_VERSION;
    use anyhow::{Result, bail, ensure};
    use windows::{
        Win32::{
            Devices::Display::*,
            Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID},
            Graphics::{
                Dxgi::{
                    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_REMOTE, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND,
                    IDXGIDevice, IDXGIFactory1,
                },
                Gdi::DISPLAYCONFIG_PATH_ACTIVE,
            },
            System::{
                SystemInformation::{IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64},
                Threading::{GetCurrentProcess, IsWow64Process2},
            },
        },
        core::Interface,
    };

    fn luid(id: LUID) -> (i32, u32) {
        (id.HighPart, id.LowPart)
    }

    fn adapters() -> Result<Vec<Adapter>> {
        // The temporary device can remain in DXGI for ten seconds after
        // detaching its monitor. Some drivers expose it as a hardware adapter.
        // Exclude only our own verified PnP instance, including on reconnect.
        let active = crate::task::active_instance()?;
        // SAFETY: the factory and adapters are COM objects used only on this thread.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let mut list = Vec::new();
        for index in 0.. {
            // SAFETY: EnumAdapters1 signals the end with DXGI_ERROR_NOT_FOUND.
            let adapter = match unsafe { factory.EnumAdapters1(index) } {
                Ok(adapter) => adapter,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => return Err(error.into()),
            };
            // SAFETY: the descriptor is read from this live adapter.
            let info = unsafe { adapter.GetDesc1()? };
            let end = info
                .Description
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(info.Description.len());
            // SAFETY: IDXGIDevice's IID is the documented driver-version query.
            // Some display-only adapters have no user-mode 3D driver.
            let driver = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }.unwrap_or_default();
            list.push(Adapter {
                luid: luid(info.AdapterLuid),
                name: String::from_utf16_lossy(&info.Description[..end]),
                model: [info.VendorId, info.DeviceId, info.SubSysId, info.Revision],
                driver,
                software: info.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 | DXGI_ADAPTER_FLAG_REMOTE.0) as u32 != 0,
                leased_display: active
                    .as_deref()
                    .is_some_and(|instance| crate::topology::owns_adapter(info.AdapterLuid, instance)),
            });
        }
        Ok(list)
    }

    /// Query all paths to include a laptop panel disabled while docked.
    /// Only an active desktop source at (0, 0) can identify the primary GPU.
    fn screens() -> Result<(bool, Option<(i32, u32)>)> {
        for _ in 0..4 {
            let (mut np, mut nm) = (0, 0);
            // SAFETY: both counts are valid writable locals.
            let status = unsafe { GetDisplayConfigBufferSizes(QDC_ALL_PATHS, &mut np, &mut nm) };
            ensure!(status == ERROR_SUCCESS, "display buffer query failed ({})", status.0);
            ensure!(np <= 16384 && nm <= 16384, "too many display paths");
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            // SAFETY: counts match the allocated buffers. QDC_ALL_PATHS needs no topology ID.
            let status = unsafe {
                QueryDisplayConfig(
                    QDC_ALL_PATHS,
                    &mut np,
                    paths.as_mut_ptr(),
                    &mut nm,
                    modes.as_mut_ptr(),
                    None,
                )
            };
            if status == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            ensure!(status == ERROR_SUCCESS, "display path query failed ({})", status.0);
            paths.truncate(np as usize);
            modes.truncate(nm as usize);
            let embedded = paths.iter().any(|path| {
                matches!(
                    path.targetInfo.outputTechnology,
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
                        | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                        | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
                        | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
                )
            });
            let primary = paths
                .iter()
                .filter(|p| p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0)
                .find_map(|path| {
                    // SAFETY: QDC_VIRTUAL_MODE_AWARE is clear, so the union contains a full mode index.
                    let index = unsafe { path.sourceInfo.Anonymous.modeInfoIdx };
                    let mode = modes.get(index as usize)?;
                    if mode.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                        || mode.adapterId != path.sourceInfo.adapterId
                        || mode.id != path.sourceInfo.id
                    {
                        return None;
                    }
                    // SAFETY: the mode's tag was checked above.
                    let point = unsafe { mode.Anonymous.sourceMode.position };
                    (point.x == 0 && point.y == 0).then(|| luid(mode.adapterId))
                });
            return Ok((embedded, primary));
        }
        bail!("display paths changed during hardware detection")
    }

    pub fn hardware() -> Result<Hardware> {
        let mut process = IMAGE_FILE_MACHINE::default();
        let mut native = IMAGE_FILE_MACHINE::default();
        // SAFETY: the current process pseudo-handle requires no cleanup and
        // both machine-type outputs are valid until the call returns.
        unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, Some(&mut native))? };
        if native != IMAGE_FILE_MACHINE_AMD64 {
            return Ok(assess(false, false, None, &[], DRIVER_VERSION));
        }
        let devices = adapters()?;
        let (embedded, primary) = if devices.iter().filter(|device| device.physical()).count() > 1 {
            screens()?
        } else {
            (false, None)
        };
        Ok(assess(true, embedded, primary, &devices, DRIVER_VERSION))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(id: u32, software: bool) -> Adapter {
        Adapter {
            luid: (0, id),
            name: format!("Adapter {id}"),
            model: [1, id, 3, 4],
            driver: 56,
            software,
            leased_display: false,
        }
    }

    #[test]
    fn only_native_x64_and_the_number_of_hardware_adapters_matter_on_laptops() {
        let machine = |x64, devices: &[Adapter]| assess(x64, true, Some((0, 1)), devices, "1");
        assert!(!machine(false, &[adapter(1, false)]).supported);
        assert!(!machine(true, &[adapter(1, false), adapter(2, false)]).supported);
        let single = machine(true, &[adapter(1, false), adapter(2, true)]);
        assert!(single.supported);
        assert_eq!(single.gpu, None);
        let software = machine(true, &[adapter(1, true)]);
        assert!(software.supported);
        assert_eq!(software.gpu, None);
    }

    #[test]
    fn retained_display_does_not_change_confirmation_or_disqualify_a_laptop() {
        let leased = || Adapter {
            leased_display: true,
            ..adapter(5, false)
        };
        for embedded in [false, true] {
            let check = |devices: &[Adapter]| assess(true, embedded, Some((0, 1)), devices, "1");
            let before = check(&[adapter(1, false)]);
            let mut devices = vec![adapter(1, false), leased()];
            assert_eq!(check(&devices), before);
            devices.push(adapter(2, false));
            let after = check(&devices);
            assert_ne!(after.fingerprint, before.fingerprint);
            assert_eq!(after.supported, !embedded);
        }
        assert_eq!(
            assess(true, false, None, &[leased()], "1"),
            assess(true, false, None, &[], "1")
        );
    }

    #[test]
    fn a_multi_gpu_desktop_follows_the_primary_source_and_not_enumeration_order() {
        let mut devices = [adapter(1, false), adapter(2, false), adapter(3, true)];
        let check = |devices: &[Adapter]| assess(true, false, Some((0, 2)), devices, "1");
        let machine = check(&devices);
        assert!(machine.supported);
        assert_eq!(machine.gpu.as_deref(), Some("Adapter 2"));
        assert_ne!(
            machine.fingerprint,
            assess(true, false, Some((0, 1)), &devices, "1").fingerprint
        );
        devices.reverse();
        assert_eq!(machine, check(&devices));
        assert_eq!(assess(true, false, None, &devices, "1").gpu, None);
    }

    #[test]
    fn confirmation_tracks_only_gpu_models_and_driver_versions_across_reboots() {
        let key = |devices: &[Adapter], version: &str| assess(true, false, None, devices, version).fingerprint;
        let mut gpu = adapter(1, false);
        let first = key(std::slice::from_ref(&gpu), "1");
        gpu.luid = (1, 2);
        gpu.name = "Renamed".into();
        assert_eq!(key(std::slice::from_ref(&gpu), "1"), first);
        assert_ne!(key(std::slice::from_ref(&gpu), "2"), first);
        gpu.driver += 1;
        assert_ne!(key(&[gpu], "1"), first);
        assert_ne!(key(&[adapter(2, false)], "1"), first);
        assert_ne!(key(&[adapter(1, false), adapter(1, false)], "1"), first);
        assert_eq!(key(&[adapter(1, true), adapter(1, false)], "1"), first);
    }
}
