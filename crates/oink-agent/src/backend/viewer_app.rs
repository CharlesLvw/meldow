//! The program that shows the screen or an application of another computer on a
//! Mac. macOS gives every process one icon in the Dock and names it after the file
//! of its bundle, so each runs in a copy of the interface program with its name.
use objc2_app_kit::NSRunningApplication;
use objc2_foundation::NSBundle;
use std::io::{Error, Result};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The folder of the copies in the data directory. They stay after the end, so
/// that an entry which the person keeps in the Dock goes on working.
const FOLDER: &str = "viewers";

/// Whether `executable` is the interface program inside such a copy.
pub fn is_copy(executable: &Path) -> bool {
    // viewers/<name>.app/Contents/MacOS/meldow
    executable
        .ancestors()
        .nth(4)
        .is_some_and(|folder| folder.ends_with(FOLDER))
}

/// Whether the person is in such a copy now. The interface program asks this,
/// and the copies have its identifier.
pub fn one_is_active() -> bool {
    let Some(identifier) = NSBundle::mainBundle().bundleIdentifier() else {
        return false;
    };
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&identifier)
        .iter()
        .filter(|running| running.isActive())
        .filter_map(|running| running.executableURL()?.path())
        .any(|path| is_copy(Path::new(&path.to_string())))
}

/// The copy called `name`. It is made anew for another build of the interface
/// program, and copies of other builds are deleted.
pub(super) fn prepare(helper: &Path, data_dir: &Path, name: &str) -> Result<PathBuf> {
    let folder = data_dir.join(FOLDER);
    let copy = folder.join(file_name(name));
    let unfinished = folder.join(".unfinished");
    let current = build(helper)?;
    std::fs::create_dir_all(&folder)?;
    for entry in std::fs::read_dir(&folder)? {
        let path = entry?.path();
        if path.is_dir()
            && (path == unfinished || build(&path).ok() != Some(current))
            && let Err(error) = std::fs::remove_dir_all(&path)
        {
            tracing::warn!(%error, "could not delete an old copy of the interface program");
        }
    }
    if build(&copy).ok() != Some(current) {
        // macOS remembers the signature of a bundle it has started, so one is
        // never changed in place. `-c` shares the disk space where it can.
        run(Command::new("/bin/cp").arg("-cRp").args([helper, &unfinished]))?;
        // The mark of a downloaded file would let macOS ask about every copy.
        run(Command::new("/usr/bin/xattr")
            .args(["-dr", "com.apple.quarantine"])
            .arg(&unfinished))?;
        std::fs::rename(&unfinished, &copy)?;
    }
    Ok(copy)
}

/// Tells two builds of the interface program apart.
fn build(app: &Path) -> Result<(u64, i64)> {
    let executable = std::fs::metadata(app.join("Contents/MacOS/meldow"))?;
    Ok((executable.len(), executable.mtime()))
}

/// `name` as the name of a bundle. A device name can hold any text.
fn file_name(name: &str) -> String {
    let name: String = name
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if matches!(c, '/' | ':') { '-' } else { c })
        .collect();
    let name = name.trim_start_matches(|c: char| c == '.' || c.is_whitespace());
    let name = name[..name.floor_char_boundary(200 - ".app".len())].trim_end();
    format!("{}.app", if name.is_empty() { "Meldow" } else { name })
}

pub(super) fn run(command: &mut Command) -> Result<()> {
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::other(format!("{:?} failed: {status}", command.get_program())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_name_makes_a_safe_file_name() {
        for (name, file) in [
            ("Office PC · 扩展屏", "Office PC · 扩展屏.app"),
            ("A/B:C\n · Extended display", "A-B-C · Extended display.app"),
            (" ..hidden", "hidden.app"),
            ("", "Meldow.app"),
            (" ../", "-.app"),
            ("...", "Meldow.app"),
        ] {
            assert_eq!(file_name(name), file);
        }
        for long in ["工作室".repeat(100), "👩‍💻".repeat(100), "a".repeat(500)] {
            let file = file_name(&long);
            assert!((190..=200).contains(&file.len()), "{}", file.len());
            assert!(long.starts_with(file.strip_suffix(".app").unwrap()));
        }
    }

    #[test]
    fn a_copy_is_kept_until_the_interface_program_is_another_build() {
        let root = tempfile::tempdir().unwrap();
        let helper = root.path().join("Meldow Test.app");
        let executable = |app: &Path| app.join("Contents/MacOS/meldow");
        std::fs::create_dir_all(executable(&helper).parent().unwrap()).unwrap();
        std::fs::write(executable(&helper), b"first").unwrap();
        let prepare = |name| prepare(&helper, root.path(), name).unwrap();

        let office = prepare("Office PC");
        assert_eq!(office, root.path().join("viewers/Office PC.app"));
        assert!(is_copy(&executable(&office)) && !is_copy(&executable(&helper)));
        assert_eq!(std::fs::read(executable(&office)).unwrap(), b"first");
        // Marks inside the copies tell a kept one from one made anew.
        let mark = |app: &Path| app.join("mark");
        std::fs::write(mark(&office), b"").unwrap();
        let studio = prepare("Studio");
        std::fs::write(mark(&studio), b"").unwrap();
        // What an interrupted copy leaves can look complete.
        let unfinished = root.path().join("viewers/.unfinished");
        std::fs::create_dir_all(executable(&unfinished).parent().unwrap()).unwrap();
        std::fs::copy(executable(&helper), executable(&unfinished)).unwrap();
        assert_eq!(prepare("Office PC"), office);
        assert!(mark(&office).exists() && mark(&studio).exists());
        assert!(!unfinished.exists());

        // The same length, so only the time of the file tells the builds apart.
        std::fs::write(executable(&helper), b"later").unwrap();
        std::fs::File::options()
            .write(true)
            .open(executable(&helper))
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60))
            .unwrap();
        assert_eq!(prepare("Office PC"), office);
        assert_eq!(std::fs::read(executable(&office)).unwrap(), b"later");
        assert!(!mark(&office).exists() && !studio.exists());
    }
}
