//! All CCD calls run on the interactive worker. Use the same non-virtual
//! index representation for query, validation and temporary application.
use super::{Endpoint, Route, State, assess, resize};
use crate::settings::{self, Mode as DisplayMode};
use anyhow::{Context, Result, bail, ensure};
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Devices::{DeviceAndDriverInstallation::*, Display::*},
        Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID, POINTL},
        Graphics::Gdi::{DISPLAYCONFIG_PATH_ACTIVE, DISPLAYCONFIG_PATH_MODE_IDX_INVALID},
    },
    core::{HRESULT, PCWSTR},
};

type Path = DISPLAYCONFIG_PATH_INFO;
type Mode = DISPLAYCONFIG_MODE_INFO;

#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub key: String,
    pub gdi_name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub hz: u32,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("origin", &(self.x, self.y))
            .field("size", &(self.width, self.height))
            .field("hz", &self.hz)
            .finish_non_exhaustive()
    }
}

fn endpoint(adapter: LUID, id: u32) -> Endpoint {
    Endpoint {
        adapter: (adapter.HighPart, adapter.LowPart),
        id,
    }
}

fn target(path: &Path) -> Endpoint {
    endpoint(path.targetInfo.adapterId, path.targetInfo.id)
}

fn source(path: &Path) -> Endpoint {
    endpoint(path.sourceInfo.adapterId, path.sourceInfo.id)
}

fn wide(value: &[u16]) -> String {
    let length = value.iter().position(|c| *c == 0).unwrap_or(value.len());
    String::from_utf16_lossy(&value[..length])
}

fn header<T>(kind: DISPLAYCONFIG_DEVICE_INFO_TYPE, adapter: LUID, id: u32) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: kind,
        size: size_of::<T>() as u32,
        adapterId: adapter,
        id,
    }
}

fn monitor_key(path: &Path) -> Result<String> {
    let mut info = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: header::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(
            DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            path.targetInfo.adapterId,
            path.targetInfo.id,
        ),
        ..Default::default()
    };
    // SAFETY: the packet type and byte count describe the whole enclosing value.
    let code = unsafe { DisplayConfigGetDeviceInfo(&mut info.header) };
    ensure!(code == 0, "monitor interface query failed ({code})");
    Ok(wide(&info.monitorDevicePath))
}

fn gdi_name(path: &Path) -> Result<String> {
    let mut info = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: header::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(
            DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            path.sourceInfo.adapterId,
            path.sourceInfo.id,
        ),
        ..Default::default()
    };
    // SAFETY: the header describes a writable source-name packet.
    let code = unsafe { DisplayConfigGetDeviceInfo(&mut info.header) };
    ensure!(
        code == 0 && info.viewGdiDeviceName[0] != 0,
        "display source name unavailable ({code})"
    );
    Ok(wide(&info.viewGdiDeviceName))
}

struct DeviceList(HDEVINFO);
impl Drop for DeviceList {
    fn drop(&mut self) {
        // SAFETY: we own the device info list returned by SetupAPI.
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

/// Follow the PnP tree to the instance from SwDeviceCreate's callback.
/// Neither a substring of the path nor a driver model identifies our device.
fn belongs_to(interface: &str, instance: &str) -> bool {
    if interface.is_empty() || instance.is_empty() {
        return false;
    }
    let path: Vec<_> = interface.encode_utf16().chain([0]).collect();
    let mut iface = SP_DEVICE_INTERFACE_DATA {
        cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
        ..Default::default()
    };
    let mut device = SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    };
    let mut needed = 0;
    // SAFETY: the interface name is terminated and the initialized output
    // structures remain live. The sizing call also supplies the device node.
    unsafe {
        let Ok(list) = SetupDiCreateDeviceInfoList(None, None) else {
            return false;
        };
        let list = DeviceList(list);
        if SetupDiOpenDeviceInterfaceW(list.0, PCWSTR(path.as_ptr()), 0, Some(&mut iface)).is_err() {
            return false;
        }
        let query = SetupDiGetDeviceInterfaceDetailW(list.0, &iface, None, 0, Some(&mut needed), Some(&mut device));
        if !query.is_err_and(|e| e.code() == HRESULT::from_win32(ERROR_INSUFFICIENT_BUFFER.0)) || needed == 0 {
            return false;
        }
        let mut node = device.DevInst;
        for _ in 0..8 {
            let mut id = [0u16; MAX_DEVICE_ID_LEN as usize];
            if CM_Get_Device_IDW(node, &mut id, 0) != CR_SUCCESS {
                break;
            }
            if wide(&id).eq_ignore_ascii_case(instance) {
                return true;
            }
            let mut parent = 0;
            if CM_Get_Parent(&mut parent, node, 0) != CR_SUCCESS {
                break;
            }
            node = parent;
        }
    }
    false
}

pub(crate) fn owns_adapter(adapter: LUID, instance: &str) -> bool {
    let mut info = DISPLAYCONFIG_ADAPTER_NAME {
        header: header::<DISPLAYCONFIG_ADAPTER_NAME>(DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME, adapter, 0),
        ..Default::default()
    };
    // SAFETY: the header describes a writable adapter-name packet.
    let code = unsafe { DisplayConfigGetDeviceInfo(&mut info.header) };
    code == 0 && belongs_to(&wide(&info.adapterDevicePath), instance)
}

fn owned(path: &Path, instance: &str) -> bool {
    owns_adapter(path.targetInfo.adapterId, instance) || monitor_key(path).is_ok_and(|key| belongs_to(&key, instance))
}

#[derive(Clone)]
struct Config {
    paths: Vec<Path>,
    modes: Vec<Mode>,
}

impl Config {
    fn query(flags: QUERY_DISPLAY_CONFIG_FLAGS) -> Result<Self> {
        for _ in 0..5 {
            let (mut np, mut nm) = (0, 0);
            // SAFETY: both counts are live, writable locals.
            let code = unsafe { GetDisplayConfigBufferSizes(flags, &mut np, &mut nm) };
            ensure!(code == ERROR_SUCCESS, "display configuration sizes failed ({})", code.0);
            ensure!(
                (1..=16384).contains(&np) && (1..=16384).contains(&nm),
                "invalid display counts"
            );
            let mut paths = vec![Path::default(); np as usize];
            let mut modes = vec![Mode::default(); nm as usize];
            // SAFETY: counts match the allocations. Neither active nor all
            // paths queries accept a database topology ID.
            let code =
                unsafe { QueryDisplayConfig(flags, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) };
            if code == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            ensure!(code == ERROR_SUCCESS && np != 0, "display query failed ({})", code.0);
            paths.truncate(np as usize);
            modes.truncate(nm as usize);
            return Ok(Self { paths, modes });
        }
        bail!("display configuration kept changing")
    }

    fn routes(&self) -> Result<Vec<Route>> {
        self.paths
            .iter()
            .map(|path| {
                // SAFETY: QDC_VIRTUAL_MODE_AWARE is deliberately absent.
                let index = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
                let mode = self.modes.get(index).context("missing active source mode")?;
                ensure!(
                    mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
                        && endpoint(mode.adapterId, mode.id) == source(path),
                    "inconsistent active source mode"
                );
                // SAFETY: the tag and the source identity were checked above.
                let data = unsafe { mode.Anonymous.sourceMode };
                ensure!(data.width > 0 && data.height > 0, "invalid source size");
                let refresh = path.targetInfo.refreshRate;
                Ok(Route {
                    source: source(path),
                    target: target(path),
                    key: monitor_key(path)?,
                    x: data.position.x,
                    y: data.position.y,
                    width: data.width,
                    height: data.height,
                    format: data.pixelFormat.0,
                    rotation: path.targetInfo.rotation.0,
                    scaling: path.targetInfo.scaling.0,
                    refresh: (refresh.Numerator, refresh.Denominator),
                })
            })
            .collect()
    }

    fn apply(&self, check_current: impl FnOnce() -> Result<()>) -> Result<()> {
        let set = |action: SET_DISPLAY_CONFIG_FLAGS| {
            let flags = SDC_USE_SUPPLIED_DISPLAY_CONFIG | action;
            // SAFETY: paths and mode indices are from a single CCD snapshot
            // with, at most, one matching new source mode and one target.
            let code = unsafe { SetDisplayConfig(Some(&self.paths), Some(&self.modes), flags) };
            tracing::info!(
                paths = self.paths.len(),
                flags = flags.0,
                code,
                "temporary display configuration"
            );
            ensure!(code == 0, "display configuration failed ({code})");
            Ok(())
        };
        set(SDC_VALIDATE)?;
        check_current()?;
        set(SDC_APPLY)
    }
}

#[derive(Clone)]
pub struct Baseline {
    saved: Config,
    routes: Vec<Route>,
}

impl std::fmt::Debug for Baseline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Baseline").field("paths", &self.routes.len()).finish()
    }
}

struct Observed {
    routes: Vec<Route>,
    owned: Option<Path>,
    state: State,
}

impl Observed {
    fn unchanged(&self, current: &Self) -> bool {
        self.state == current.state
            && self.routes == current.routes
            && self.owned.as_ref().map(target) == current.owned.as_ref().map(target)
    }

    fn independent(&self) -> Result<(&Path, &Route)> {
        ensure!(
            self.state == State::Independent,
            "unsafe display layout ({:?})",
            self.state
        );
        let path = self.owned.as_ref().context("missing virtual display path")?;
        let route = self
            .routes
            .iter()
            .find(|r| r.target == target(path))
            .context("missing virtual display mode")?;
        ensure!(
            route.rotation == DISPLAYCONFIG_ROTATION_IDENTITY.0,
            "rotated displays are unsupported"
        );
        ensure!(
            route.key.starts_with(r"\\?\DISPLAY#") && route.key.is_ascii(),
            "unexpected virtual display identity"
        );
        ensure!(
            path.targetInfo.targetAvailable.as_bool(),
            "virtual monitor is unplugging"
        );
        Ok((path, route))
    }

    fn extension(&self) -> Result<Target> {
        let (path, route) = self.independent()?;
        let (n, d) = route.refresh;
        let hz = if d == 0 {
            0
        } else {
            ((u64::from(n) + u64::from(d) / 2) / u64::from(d)) as u32
        };
        Ok(Target {
            key: route.key.clone(),
            gdi_name: gdi_name(path)?,
            x: route.x,
            y: route.y,
            width: route.width,
            height: route.height,
            hz,
        })
    }
}

impl Baseline {
    pub fn capture() -> Result<Self> {
        let saved = Config::query(QDC_ONLY_ACTIVE_PATHS)?;
        let routes = saved.routes()?;
        ensure!(routes.iter().any(Route::primary), "no primary display");
        tracing::info!(paths = routes.len(), "saved display configuration before extension");
        Ok(Self { saved, routes })
    }

    fn observe(&self, instance: &str) -> Result<Observed> {
        let current = Config::query(QDC_ONLY_ACTIVE_PATHS)?;
        let routes = current.routes()?;
        let owned = current
            .paths
            .into_iter()
            .find(|path| !self.routes.iter().any(|r| r.target == target(path)) && owned(path, instance));
        let state = assess(&self.routes, &routes, owned.as_ref().map(target));
        Ok(Observed { routes, owned, state })
    }

    /// A successful automatic extension never issues a display write.
    /// Windows can publish the new path before its PnP interfaces are ready.
    pub fn attach(&self, instance: &str) -> Result<Target> {
        let start = Instant::now();
        let mut changed = false;
        let mut next_search = start + Duration::from_millis(650);
        loop {
            let now = Instant::now();
            ensure!(
                now.duration_since(start) < Duration::from_secs(6),
                "display arrival timed out"
            );
            let active = self.observe(instance)?;
            match active.state {
                State::Independent => {
                    let display = active.extension()?;
                    tracing::info!(
                        paths = active.routes.len(),
                        elapsed_ms = start.elapsed().as_millis() as u64,
                        automatic = !changed,
                        "verified independent extended display"
                    );
                    return Ok(display);
                }
                State::OriginalChanged => {
                    self.restore(instance, true)?;
                    bail!("an original screen changed during display arrival");
                }
                State::Foreign => {
                    ensure!(
                        self.routes.iter().all(|r| active.routes.contains(r)),
                        "another screen changed during display arrival"
                    );
                }
                State::Mirrored | State::Detached => {
                    if !changed && (active.state == State::Mirrored || now >= next_search) {
                        next_search = now + Duration::from_millis(250);
                        let all = Config::query(QDC_ALL_PATHS)?;
                        if let Some(candidate) = all.paths.iter().find(|p| {
                            p.targetInfo.targetAvailable.as_bool()
                                && active.owned.as_ref().is_none_or(|old| target(old) == target(p))
                                && self
                                    .routes
                                    .iter()
                                    .all(|r| r.source != source(p) && r.target != target(p))
                                && owned(p, instance)
                        }) {
                            self.extend(instance, &active, *candidate)?;
                            changed = true;
                        } else if active.state == State::Mirrored {
                            bail!("the virtual monitor has no independent display source");
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(60));
        }
    }

    fn extend(&self, instance: &str, active: &Observed, path: Path) -> Result<()> {
        let rightmost = self
            .routes
            .iter()
            .max_by_key(|r| i64::from(r.x) + i64::from(r.width))
            .context("missing original display")?;
        let right = i32::try_from(i64::from(rightmost.x) + i64::from(rightmost.width))?;
        // Let Windows select the initial target signal. Once a viewer
        // reports its size, set_mode specifies the exact registered rate.
        let mode = DisplayMode {
            width: 1920,
            height: 1080,
            hz: 0,
        };
        self.apply_mode(instance, active, path, (right, rightmost.y), mode)
    }

    fn apply_mode(
        &self,
        instance: &str,
        active: &Observed,
        mut path: Path,
        (x, y): (i32, i32),
        mode: DisplayMode,
    ) -> Result<()> {
        // Append the owned route last, preserving the original paths, priority,
        // source and target signal modes. Omit ONLY the virtual target signal
        // so Windows chooses the timing that matches our explicit refresh.
        let mut config = self.saved.clone();
        let data = DISPLAYCONFIG_SOURCE_MODE {
            width: mode.width,
            height: mode.height,
            pixelFormat: DISPLAYCONFIG_PIXELFORMAT_32BPP,
            position: POINTL { x, y },
        };
        path.flags = DISPLAYCONFIG_PATH_ACTIVE;
        path.sourceInfo.Anonymous.modeInfoIdx = config.modes.len() as u32;
        path.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        path.targetInfo.rotation = DISPLAYCONFIG_ROTATION_IDENTITY;
        path.targetInfo.scaling = DISPLAYCONFIG_SCALING_PREFERRED;
        path.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
            Numerator: mode.hz,
            Denominator: u32::from(mode.hz != 0),
        };
        path.targetInfo.scanLineOrdering = if mode.hz == 0 {
            DISPLAYCONFIG_SCANLINE_ORDERING_UNSPECIFIED
        } else {
            DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE
        };
        config.modes.push(Mode {
            infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
            adapterId: path.sourceInfo.adapterId,
            id: path.sourceInfo.id,
            Anonymous: DISPLAYCONFIG_MODE_INFO_0 { sourceMode: data },
        });
        config.paths.push(path);
        config.apply(|| {
            ensure!(
                active.unchanged(&self.observe(instance)?) && owned(&path, instance),
                "display ownership changed before extension"
            );
            Ok(())
        })
    }

    /// Set only the live virtual source. No write uses a reusable GDI name.
    /// Read back the actual desktop, including the effective refresh, before
    /// reporting new bounds to the encoder or input router.
    pub fn set_mode(&self, instance: &str, mode: DisplayMode) -> Result<Target> {
        ensure!(settings::modes().contains(&mode), "unregistered virtual display mode");
        let active = self.observe(instance)?;
        let (path, original) = active.independent()?;
        let previous = active.extension()?;
        if (previous.width, previous.height, previous.hz) == (mode.width, mode.height, mode.hz) {
            return Ok(previous);
        }
        let origin = resize::position(&self.routes, original, mode)
            .context("no independent placement for the virtual display")?;
        self.apply_mode(instance, &active, *path, origin, mode)?;
        let deadline = Instant::now() + Duration::from_millis(400);
        loop {
            let observed = self.observe(instance)?;
            let (_, current) = observed.independent()?;
            ensure!(
                resize::same_binding(original, current),
                "virtual monitor changed during resize"
            );
            let actual = observed.extension()?;
            if (actual.width, actual.height, actual.hz) == (mode.width, mode.height, mode.hz)
                || Instant::now() >= deadline
            {
                tracing::info!(requested = ?mode, ?actual, "verified virtual display mode");
                return Ok(actual);
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    pub fn check(&self, instance: &str) -> Result<Target> {
        self.observe(instance)?.extension()
    }

    /// Never replay a saved desktop over a new physical screen. On error
    /// the caller closes the software device immediately, without a grace period.
    pub fn detach(&self, instance: &str) -> Result<()> {
        self.restore(instance, false)
    }

    fn restore(&self, instance: &str, during_arrival: bool) -> Result<()> {
        let active = self.observe(instance)?;
        tracing::info!(paths = active.routes.len(), state = ?active.state, "detaching extended display");
        match active.state {
            State::Detached => return Ok(()),
            State::Foreign => bail!("another display was connected or replaced"),
            // After activation a person may have deliberately changed the
            // primary display or mode. Drop the temporary device instead of
            // overwriting those changes with the pre-session snapshot.
            State::OriginalChanged if !during_arrival => bail!("original screens changed after activation"),
            State::OriginalChanged | State::Mirrored | State::Independent => {}
        }
        self.saved.apply(|| {
            let current = self.observe(instance)?;
            ensure!(active.unchanged(&current), "display layout changed before restoration");
            if active.state == State::OriginalChanged {
                let all = Config::query(QDC_ALL_PATHS)?;
                // Without any trace of this device, the change cannot be
                // attributed to it. Never overwrite an unrelated layout edit.
                ensure!(
                    current.owned.is_some() || all.paths.iter().any(|path| owned(path, instance)),
                    "virtual display disappeared before restoration"
                );
                for old in &self.routes {
                    ensure!(
                        all.paths.iter().any(|path| path.targetInfo.targetAvailable.as_bool()
                            && target(path) == old.target
                            && monitor_key(path).is_ok_and(|key| key.eq_ignore_ascii_case(&old.key))),
                        "an original monitor is no longer available"
                    );
                }
            }
            Ok(())
        })?;
        for _ in 0..8 {
            if self.restored() {
                tracing::info!(paths = self.routes.len(), "restored original screens");
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        bail!("could not verify original display configuration")
    }

    pub fn restored(&self) -> bool {
        Config::query(QDC_ONLY_ACTIVE_PATHS)
            .and_then(|c| c.routes())
            .is_ok_and(|current| current.len() == self.routes.len() && self.routes.iter().all(|r| current.contains(r)))
    }
}
