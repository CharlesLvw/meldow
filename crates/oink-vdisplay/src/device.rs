//! Operations on the installed driver archive. The privileged caller only
//! accepts fixed verbs. Neither a file name nor a script comes from IPC.
use crate::{Change, State, hardware::hardware, settings::settings_xml};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsString,
    io::Write,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_CANCELLED, WAIT_OBJECT_0},
        Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
            SystemInformation::GetSystemDirectoryW,
            Threading::{CREATE_NO_WINDOW, GetExitCodeProcess, WaitForSingleObject},
        },
        UI::{
            Shell::{
                FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
                SHGetKnownFolderPath, ShellExecuteExW,
            },
            WindowsAndMessaging::SW_HIDE,
        },
    },
    core::{HRESULT, PCWSTR, w},
};

const SCRIPT: &str = include_str!("../../../packaging/windows/DisplayDriver.ps1");

pub(crate) fn system_directory() -> Result<PathBuf> {
    let mut buffer = [0u16; 32768];
    // SAFETY: the buffer receives a UTF-16 path and is checked for truncation.
    let n = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    ensure!(n > 0 && n < buffer.len(), "Windows system directory unavailable");
    Ok(PathBuf::from(OsString::from_wide(&buffer[..n])))
}

pub fn install_directory() -> Result<PathBuf> {
    // SAFETY: a fixed folder ID and the current token. Copy the returned
    // allocation before releasing it with the shell's COM allocator.
    let root = unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)?;
        let path = PathBuf::from(OsString::from_wide(raw.as_wide()));
        CoTaskMemFree(Some(raw.0.cast()));
        path
    };
    let dir = root.join("Meldow Test");
    ensure!(
        dir.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0,
        "invalid display driver installation directory"
    );
    Ok(dir)
}

pub fn check_installed_cli() -> Result<()> {
    let expected = install_directory()?.join("meldow-agent.exe");
    ensure!(
        expected.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
            && std::env::current_exe()?.canonicalize()? == expected.canonicalize()?,
        "the display driver operation requires the installed command"
    );
    Ok(())
}

/// Pass the settings as data separate from the fixed script. Even a graphics
/// adapter name containing shell syntax is never interpreted as code.
fn run(change: Option<Change>) -> Result<(u32, Vec<u8>)> {
    let (action, settings) = match change {
        None => ("status", String::new()),
        Some(Change::Install) => {
            let machine = hardware()?;
            ensure!(machine.supported, "unsupported display hardware");
            ("install", settings_xml(machine.gpu.as_deref()))
        }
        Some(Change::Uninstall) => ("uninstall", String::new()),
    };
    let dir = system_directory()?;
    let windows = dir.parent().context("Windows directory unavailable")?;
    let shell = dir.join("WindowsPowerShell/v1.0");
    let program = shell.join("powershell.exe");
    let command = format!(
        r#"
$ErrorActionPreference='Stop'
$Action='{action}'
$Cleanup=$false
$InstallDir=Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Meldow Test'
[Console]::InputEncoding=[Text.UTF8Encoding]::new($false)
$parts=[Console]::In.ReadToEnd().Split([char]0)
if ($parts.Count -ne 2) {{ exit 1 }}
$SettingsXml=$parts[0]
& ([ScriptBlock]::Create($parts[1]))
"#
    );
    let mut child = Command::new(program)
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", &command])
        .current_dir(&dir)
        .env("SystemRoot", windows)
        .env("WINDIR", windows)
        .env("PATH", std::env::join_paths([&dir, &shell, &dir.join("Wbem")])?)
        .env("PSModulePath", shell.join("Modules"))
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().context("installer input unavailable")?;
    // Only a status token is returned. The child must consume the entire
    // script before executing anything, so a short write cannot run a prefix.
    let body = format!("{settings}\0{SCRIPT}");
    let written = input.write_all(body.as_bytes());
    drop(input);
    let timeout = Duration::from_secs(if change.is_some() { 105 } else { 15 });
    let started = Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if written.is_err() || started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("display driver command did not finish");
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    written?;
    let output = child.wait_with_output()?;
    Ok((output.status.code().unwrap_or(1) as u32, output.stdout))
}

pub fn inspect() -> Result<State> {
    let (code, result) = run(None)?;
    ensure!(code == 0, "driver inspection failed");
    Ok(State::inspection(&result))
}

/// Only the interactive session can identify the GPU driving the primary
/// screen. Do not confirm a configuration prepared for a different GPU.
pub fn inspect_for(machine: &crate::hardware::Hardware) -> Result<State> {
    let state = inspect()?;
    if state == State::Installed {
        use std::io::Read;
        let mut xml = String::new();
        std::fs::File::open(r"C:\VirtualDisplayDriver\vdd_settings.xml")?
            .take(65537)
            .read_to_string(&mut xml)?;
        if xml != settings_xml(machine.gpu.as_deref()) {
            return Ok(State::NotLoaded);
        }
    }
    Ok(state)
}

pub fn complete(change: Change) -> Result<u8> {
    check_installed_cli()?;
    let (code, _) = run(Some(change))?;
    Ok(match code {
        0 => 0,
        2 => 2,
        3 => 3,
        _ => 1,
    })
}

/// Called on a dedicated thread, which can wait for the user's UAC decision.
pub fn request(change: Change) -> Result<State> {
    let exe = install_directory()?.join("meldow-agent.exe");
    ensure!(
        exe.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0,
        "invalid display driver command"
    );
    let path: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(path.as_ptr()),
        lpParameters: match change {
            Change::Install => w!("display-driver install"),
            Change::Uninstall => w!("display-driver uninstall"),
        },
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: this worker initializes its own apartment; all command strings
    // are NUL-terminated and remain live until the synchronous launch returns.
    let launch = unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = ShellExecuteExW(&mut info);
        CoUninitialize();
        result
    };
    if let Err(error) = launch {
        if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
            return Ok(State::Cancelled);
        }
        return Err(error.into());
    }
    ensure!(!info.hProcess.is_invalid(), "installer did not start");
    let mut code = 1;
    // SAFETY: SEE_MASK_NOCLOSEPROCESS returns our process handle. Close it
    // on every path, including a timeout. Do not interrupt rollback.
    let completed = unsafe {
        let ok = WaitForSingleObject(info.hProcess, 110_000) == WAIT_OBJECT_0
            && GetExitCodeProcess(info.hProcess, &mut code).is_ok();
        let _ = CloseHandle(info.hProcess);
        ok
    };
    ensure!(completed, "display driver installer timed out");
    match code {
        0 => inspect(),
        2 => Ok(State::Unmanaged),
        3 => Ok(State::Cancelled),
        _ => Ok(State::Error),
    }
}
