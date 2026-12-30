//! A one-client, local-only liveness channel. Both sides send only one
//! constant byte. The driver ID comes from the protected machine receipt.
use super::{Handle, POLL, active_instance};
use crate::device;
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, HANDLE, HLOCAL,
            LocalFree,
        },
        Security::{
            Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
            GetTokenInformation, IsWellKnownSid, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
            TokenUser, WinLocalSystemSid,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_GENERIC_READ, FILE_SHARE_MODE, FILE_WRITE_ATTRIBUTES,
            FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION,
            SECURITY_SQOS_PRESENT, WriteFile,
        },
        System::{
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeClientSessionId,
                GetNamedPipeServerSessionId, PIPE_NOWAIT, PIPE_REJECT_REMOTE_CLIENTS, PeekNamedPipe,
                SetNamedPipeHandleState,
            },
            RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId},
            Threading::{
                GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken, PROCESS_NAME_FORMAT,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
            },
        },
    },
    core::{HRESULT, PCWSTR, PWSTR, w},
};

const PIPE: PCWSTR = w!(r"\\.\pipe\MeldowTest.DisplayDriver.Lease");
const PULSE: u8 = 1;

pub(super) fn require_system() -> Result<()> {
    let mut session = u32::MAX;
    let mut token = HANDLE::default();
    // SAFETY: the process pseudo-handle is valid, and the output locals
    // outlive the calls. OpenProcessToken transfers one handle to us.
    let token = unsafe {
        ProcessIdToSessionId(GetCurrentProcessId(), &mut session)?;
        ensure!(session == 0, "display task requires session zero");
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        Handle::take(token)
    };
    let mut storage = [0usize; 32];
    let mut bytes = 0;
    // SAFETY: word-aligned storage fits TOKEN_USER and the largest SID.
    // GetTokenInformation validates its size before returning this pointer.
    unsafe {
        GetTokenInformation(
            token.raw(),
            TokenUser,
            Some(storage.as_mut_ptr().cast()),
            size_of_val(&storage) as u32,
            &mut bytes,
        )?;
        let user = &*storage.as_ptr().cast::<TOKEN_USER>();
        ensure!(
            IsWellKnownSid(user.User.Sid, WinLocalSystemSid).as_bool(),
            "display task requires SYSTEM"
        );
    }
    Ok(())
}

fn server() -> Result<Handle> {
    // Users get FILE_GENERIC_READ, FILE_WRITE_DATA and FILE_WRITE_ATTRIBUTES.
    // FILE_GENERIC_WRITE would also grant FILE_CREATE_PIPE_INSTANCE.
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the descriptor is valid until CreateNamedPipe has copied it,
    // and the single returned pipe handle has no other owner.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("O:SYG:SYD:P(A;;GA;;;SY)(A;;0x12018b;;;BU)"),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let raw = CreateNamedPipeW(
            PIPE,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            128,
            128,
            0,
            Some(&security),
        );
        let result = if raw.is_invalid() {
            Err(windows::core::Error::from_thread())
        } else {
            Ok(Handle::take(raw))
        };
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        Ok(result?)
    }
}

pub(super) fn connect() -> Result<Option<Handle>> {
    // SAFETY: the fixed name is NUL terminated. The client explicitly
    // limits impersonation and takes sole ownership of a successful handle.
    let raw = unsafe {
        CreateFileW(
            PIPE,
            FILE_GENERIC_READ.0 | FILE_WRITE_DATA.0 | FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            None,
        )
    };
    match raw {
        Ok(raw) => {
            // SAFETY: this is a newly opened local pipe and both pointers
            // remain valid while the kernel reads or writes their values.
            let pipe = unsafe {
                let pipe = Handle::take(raw);
                let mut session = u32::MAX;
                GetNamedPipeServerSessionId(pipe.raw(), &mut session)?;
                ensure!(session == 0, "display task is not in session zero");
                SetNamedPipeHandleState(pipe.raw(), Some(&PIPE_NOWAIT), None, None)?;
                pipe
            };
            pulse(&pipe)?;
            Ok(Some(pipe))
        }
        Err(error)
            if [ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY]
                .iter()
                .any(|code| error.code() == HRESULT::from_win32(code.0)) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn verify_backend(pipe: &Handle) -> Result<Handle> {
    let mut pid = 0;
    let mut session = 0;
    let mut actual = 0;
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    // SAFETY: process and session IDs come from the kernel, never from the
    // lease byte. The process remains open for the entire display lifetime.
    let process = unsafe {
        GetNamedPipeClientProcessId(pipe.raw(), &mut pid)?;
        GetNamedPipeClientSessionId(pipe.raw(), &mut session)?;
        ensure!(
            session != 0 && session != u32::MAX && session == WTSGetActiveConsoleSessionId(),
            "display task requires the active console"
        );
        let process = Handle::take(OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )?);
        ProcessIdToSessionId(pid, &mut actual)?;
        ensure!(session == actual, "display client session changed");
        QueryFullProcessImageNameW(
            process.raw(),
            PROCESS_NAME_FORMAT(0),
            PWSTR(path.as_mut_ptr()),
            &mut len,
        )?;
        process
    };
    let path = PathBuf::from(OsString::from_wide(&path[..len as usize]));
    let expected = device::install_directory()?.join("meldow.exe");
    // Compare the untrusted process path textually before touching the file
    // system. A caller must never make SYSTEM resolve a path of its choice.
    ensure!(
        path.as_os_str().eq_ignore_ascii_case(expected.as_os_str()),
        "unexpected display client"
    );
    Ok(process)
}

pub(super) fn accept(stop: &Handle) -> Result<(Handle, Handle)> {
    let pipe = server()?;
    let deadline = Instant::now() + Duration::from_secs(4);
    while stop.pending() && Instant::now() < deadline {
        // SAFETY: a synchronous, nonblocking server handle with no OVERLAPPED.
        // Only ERROR_PIPE_CONNECTED denotes an established nonblocking client.
        match unsafe { ConnectNamedPipe(pipe.raw(), None) } {
            Err(error) if error.code() == HRESULT::from_win32(ERROR_PIPE_CONNECTED.0) => {
                let process = verify_backend(&pipe)?;
                return Ok((pipe, process));
            }
            Err(error) if error.code() != HRESULT::from_win32(ERROR_PIPE_LISTENING.0) => return Err(error.into()),
            _ => thread::sleep(POLL),
        }
    }
    bail!("no local display lease")
}

pub(super) fn pulse(pipe: &Handle) -> Result<()> {
    let mut written = 0;
    // SAFETY: a single fixed byte on a borrowed, nonblocking pipe.
    unsafe { WriteFile(pipe.raw(), Some(&[PULSE]), Some(&mut written), None)? };
    ensure!(written == 1, "display task is not reading the lease");
    Ok(())
}

pub(super) fn received(pipe: &Handle) -> Result<bool> {
    let mut available = 0;
    // SAFETY: only the count is requested. A disconnected pipe reports an
    // error immediately instead of looking like an idle client.
    unsafe { PeekNamedPipe(pipe.raw(), None, 0, None, Some(&mut available), None)? };
    if available == 0 {
        return Ok(false);
    }
    let mut data = [0u8; 128];
    let mut length = 0;
    // SAFETY: the byte count cannot exceed the writable slice and there is
    // only one reader on this end of the pipe.
    unsafe { ReadFile(pipe.raw(), Some(&mut data), Some(&mut length), None)? };
    ensure!(
        length > 0 && data[..length as usize].iter().all(|b| *b == PULSE),
        "invalid display lease"
    );
    Ok(true)
}

pub(super) fn wait_ready(pipe: &Handle, deadline: Instant) -> Result<String> {
    let mut next = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        if received(pipe)? {
            return active_instance()?.context("display task did not publish a device");
        }
        if Instant::now() >= next {
            pulse(pipe)?;
            next = Instant::now() + Duration::from_millis(400);
        }
        thread::sleep(POLL);
    }
    bail!("temporary display creation timed out")
}
