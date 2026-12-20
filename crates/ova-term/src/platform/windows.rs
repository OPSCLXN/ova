//! Windows terminal backend via the Win32 console API (VT mode).

use std::io;
use std::time::Duration;

use ova_core::Size;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::Console::{
    GetConsoleCP, GetConsoleMode, GetConsoleOutputCP, GetConsoleScreenBufferInfo, GetStdHandle,
    SetConsoleCP, SetConsoleMode, SetConsoleOutputCP, CONSOLE_MODE, CONSOLE_SCREEN_BUFFER_INFO,
    DISABLE_NEWLINE_AUTO_RETURN, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
    ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
    STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};

use super::Stream;

const CP_UTF8: u32 = 65001;

/// Saved console modes and code pages. Holds no handles (re-fetched on
/// restore), so it is `Send` for the panic-restore global.
#[derive(Clone, Copy)]
pub(crate) struct RawState {
    in_mode: CONSOLE_MODE,
    out_mode: CONSOLE_MODE,
    in_cp: u32,
    out_cp: u32,
}

impl std::fmt::Debug for RawState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RawState(..)")
    }
}

fn std_handle(which: STD_HANDLE) -> io::Result<HANDLE> {
    // SAFETY: `GetStdHandle` is safe for the well-known STD_* identifiers.
    let h = unsafe { GetStdHandle(which) };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(h)
}

pub(crate) fn enter_raw() -> io::Result<RawState> {
    let hin = std_handle(STD_INPUT_HANDLE)?;
    let hout = std_handle(STD_OUTPUT_HANDLE)?;

    let mut in_mode: CONSOLE_MODE = 0;
    let mut out_mode: CONSOLE_MODE = 0;
    // SAFETY: handles are valid; out-pointers reference locals we own.
    if unsafe { GetConsoleMode(hin, &mut in_mode) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { GetConsoleMode(hout, &mut out_mode) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both calls are parameterless console queries.
    let in_cp = unsafe { GetConsoleCP() };
    let out_cp = unsafe { GetConsoleOutputCP() };

    let new_in = (in_mode & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT))
        | ENABLE_VIRTUAL_TERMINAL_INPUT;
    let new_out = out_mode
        | ENABLE_PROCESSED_OUTPUT
        | ENABLE_VIRTUAL_TERMINAL_PROCESSING
        | DISABLE_NEWLINE_AUTO_RETURN;

    // SAFETY: handles are valid; modes are plain bitflags.
    if unsafe { SetConsoleMode(hin, new_in) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { SetConsoleMode(hout, new_out) } == 0 {
        let err = io::Error::last_os_error();
        // SAFETY: best-effort rollback of the input mode we just changed.
        unsafe { SetConsoleMode(hin, in_mode) };
        return Err(err);
    }
    // UTF-8 I/O so our byte stream renders as written. Best effort.
    // SAFETY: both set a valid code page identifier.
    unsafe {
        SetConsoleOutputCP(CP_UTF8);
        SetConsoleCP(CP_UTF8);
    }

    Ok(RawState {
        in_mode,
        out_mode,
        in_cp,
        out_cp,
    })
}

pub(crate) fn restore(state: &RawState) -> io::Result<()> {
    let hin = std_handle(STD_INPUT_HANDLE)?;
    let hout = std_handle(STD_OUTPUT_HANDLE)?;
    // SAFETY: valid handles; restoring previously captured, valid values.
    unsafe {
        SetConsoleMode(hin, state.in_mode);
        SetConsoleMode(hout, state.out_mode);
        SetConsoleCP(state.in_cp);
        SetConsoleOutputCP(state.out_cp);
    }
    Ok(())
}

pub(crate) fn size() -> io::Result<Size> {
    let hout = std_handle(STD_OUTPUT_HANDLE)?;
    // SAFETY: `CONSOLE_SCREEN_BUFFER_INFO` is POD; zeroing is a valid start.
    let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: valid handle and out-pointer.
    if unsafe { GetConsoleScreenBufferInfo(hout, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let w = (info.srWindow.Right - info.srWindow.Left + 1).max(1) as u16;
    let h = (info.srWindow.Bottom - info.srWindow.Top + 1).max(1) as u16;
    Ok(Size::new(w, h))
}

pub(crate) fn is_tty(stream: Stream) -> bool {
    let which = match stream {
        Stream::Stdin => STD_INPUT_HANDLE,
        Stream::Stdout => STD_OUTPUT_HANDLE,
    };
    // SAFETY: safe for the well-known STD_* identifiers.
    let h = unsafe { GetStdHandle(which) };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return false;
    }
    let mut mode: CONSOLE_MODE = 0;
    // SAFETY: valid handle and out-pointer; a console handle answers this.
    unsafe { GetConsoleMode(h, &mut mode) != 0 }
}

pub(crate) fn read_timeout(buf: &mut [u8], timeout: Option<Duration>) -> io::Result<usize> {
    let h = std_handle(STD_INPUT_HANDLE)?;
    let ms: u32 = match timeout {
        None => INFINITE,
        Some(d) => {
            let m = d.as_millis();
            // Avoid the INFINITE sentinel for finite waits.
            if m >= u128::from(INFINITE) {
                INFINITE - 1
            } else {
                m as u32
            }
        }
    };

    // SAFETY: valid console input handle.
    let wait = unsafe { WaitForSingleObject(h, ms) };
    if wait == WAIT_TIMEOUT {
        return Ok(0);
    }
    if wait != WAIT_OBJECT_0 {
        // Abandoned / failed: report no data rather than erroring the loop.
        return Ok(0);
    }

    let mut read: u32 = 0;
    let to_read = buf.len().min(u32::MAX as usize) as u32;
    // SAFETY: `buf` is valid for `to_read` bytes; `read` is a valid out-ptr.
    let ok = unsafe {
        ReadFile(
            h,
            buf.as_mut_ptr().cast(),
            to_read,
            &mut read,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(read as usize)
}

pub(crate) fn write_stdout(mut bytes: &[u8]) -> io::Result<()> {
    let h = std_handle(STD_OUTPUT_HANDLE)?;
    while !bytes.is_empty() {
        let mut written: u32 = 0;
        let to_write = bytes.len().min(u32::MAX as usize) as u32;
        // SAFETY: `bytes` is valid for `to_write` bytes; `written` is valid.
        let ok = unsafe {
            WriteFile(
                h,
                bytes.as_ptr(),
                to_write,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if written == 0 {
            break;
        }
        bytes = &bytes[written as usize..];
    }
    Ok(())
}
