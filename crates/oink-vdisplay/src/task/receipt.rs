//! The receipt is written only by the fixed installer and the SYSTEM task.
//! Never let a callback or a registry value select a file or command.
use crate::{DRIVER_VERSION, State, device, settings::settings_xml};
use anyhow::{Result, ensure};
use std::{fs::File, io::Read, os::windows::fs::OpenOptionsExt, path::Path};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND},
        Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ},
        System::Registry::{
            HKEY, HKEY_LOCAL_MACHINE, KEY_SET_VALUE, KEY_WOW64_64KEY, REG_SZ, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY,
            RegCloseKey, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
        },
    },
    core::{PCWSTR, w},
};

const KEY: PCWSTR = w!(r"SOFTWARE\MeldowTest\DisplayDriver");
const ACTIVE: PCWSTR = w!("ActiveInstance");

fn value(name: PCWSTR) -> Result<Option<String>> {
    let mut data = [0u16; 512];
    let mut bytes = size_of_val(&data) as u32;
    // SAFETY: both names are static NUL-terminated strings. Only a bounded
    // REG_SZ is requested and its returned length is measured in bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            KEY,
            name,
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Ok(None);
    }
    status.ok()?;
    let units = bytes as usize / 2;
    ensure!(
        units > 0 && units <= data.len() && data[units - 1] == 0 && !data[..units - 1].contains(&0),
        "invalid display receipt"
    );
    Ok(Some(String::from_utf16(&data[..units - 1])?))
}

pub(super) fn owned_instance(instance: &str) -> bool {
    // PnP may decorate the instance component. Keep the actual returned
    // string intact and constrain its namespace to this enumerator.
    let mut parts = instance.split('\\');
    instance.len() < 200
        && parts.next().is_some_and(|s| s.eq_ignore_ascii_case("SWD"))
        && parts
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("MeldowTestDisplay"))
        && parts
            .next()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_graphic()))
        && parts.next().is_none()
}

pub(super) fn active_instance() -> Result<Option<String>> {
    let instance = value(ACTIVE)?;
    ensure!(
        instance.as_deref().is_none_or(owned_instance),
        "foreign display instance in receipt"
    );
    Ok(instance)
}

struct Receipt(HKEY);

impl Receipt {
    fn open() -> Result<Self> {
        let mut key = HKEY::default();
        // SAFETY: only open the existing 64-bit machine key. Never recreate
        // a receipt the installer has already removed.
        unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, KEY, None, KEY_SET_VALUE | KEY_WOW64_64KEY, &mut key).ok()? };
        Ok(Self(key))
    }
}

impl Drop for Receipt {
    fn drop(&mut self) {
        // SAFETY: this is the sole handle returned by RegOpenKeyExW.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

pub(super) fn publish(instance: &str) -> Result<()> {
    let key = Receipt::open()?;
    let data: Vec<_> = instance.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    // SAFETY: the fixed values receive the callback's exact terminated
    // UTF-16 ID. The last ID remains available for a later uninstall.
    unsafe {
        RegSetValueExW(key.0, w!("LastInstance"), None, REG_SZ, Some(&data)).ok()?;
        RegSetValueExW(key.0, ACTIVE, None, REG_SZ, Some(&data)).ok()?;
    }
    Ok(())
}

pub(super) fn clear() -> Result<()> {
    let key = Receipt::open()?;
    // SAFETY: only clear the transient value, never the receipt itself.
    let status = unsafe { RegDeleteValueW(key.0, ACTIVE) };
    if status != ERROR_FILE_NOT_FOUND {
        status.ok()?;
    }
    Ok(())
}

fn matches_settings(xml: &str) -> bool {
    let Some((_, rest)) = xml.split_once("<friendlyname>") else {
        return false;
    };
    let Some((name, _)) = rest.split_once("</friendlyname>") else {
        return false;
    };
    // The interactive installer selected the GPU. Session zero has no
    // display topology, so preserve only that value when reconstructing the
    // current version's one-monitor mode list. Reject any other change.
    let gpu = name
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    settings_xml(Some(&gpu)) == xml
}

/// Pin the protected directory and both files throughout the device lifetime.
/// The installer checks for reparse points, verifies the owner/DACL of each
/// item and matches the marker, published INF and both task definitions.
pub(super) fn validate() -> Result<[File; 3]> {
    ensure!(
        value(w!("Version"))?.as_deref() == Some(DRIVER_VERSION),
        "display driver version mismatch"
    );
    let directory = Path::new(r"C:\VirtualDisplayDriver");
    let open = |path: &Path| {
        File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(path)
    };
    let folder = open(directory)?;
    let owner = open(&directory.join(".meldow-owner"))?;
    let mut settings = open(&directory.join("vdd_settings.xml"))?;
    ensure!(
        device::inspect()? == State::Installed,
        "display package ownership could not be verified"
    );
    ensure!(settings.metadata()?.len() <= 65536, "display configuration too large");
    let mut xml = String::new();
    settings.read_to_string(&mut xml)?;
    ensure!(matches_settings(&xml), "display settings require repair");
    Ok([folder, owner, settings])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_installed_enumerator_can_supply_a_display() {
        assert!(owned_instance(r"SWD\MeldowTestDisplay\MttVDD"));
        assert!(!owned_instance(r"SWD\Other\MttVDD"));
        assert!(!owned_instance(r"ROOT\MttVDD\0001"));
        assert!(!owned_instance(r"SWD\MeldowTestDisplay\"));
        assert!(!owned_instance(r"SWD\MeldowTestDisplay\MttVDD\extra"));
    }

    #[test]
    fn grant_only_the_installed_gpu_and_fixed_mode_list() {
        let xml = settings_xml(Some("A & B <Display> 'Test'"));
        assert!(matches_settings(&xml));
        assert!(matches_settings(&settings_xml(None)));
        assert!(!matches_settings(&xml.replace("<count>1", "<count>2")));
        assert!(!matches_settings(&xml.replace("<width>1920", "<width>1924")));
        assert!(!matches_settings(&xml.replace("A &amp;", "<count>2</count>")));
    }
}
