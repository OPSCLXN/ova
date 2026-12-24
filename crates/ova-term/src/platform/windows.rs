//! Windows terminal backend via the Win32 console API (VT mode).
//!
//! In this mode the console turns keys into the same sequences as other
//! terminals. They are read as console records rather than as a file: that is
//! the only way to receive all of Unicode, and changes of size.

use std::io;
use std::sync::Mutex;
use std::time::Duration;

use ova_core::Size;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::Console::{
    FlushConsoleInputBuffer, GetConsoleCP, GetConsoleMode, GetConsoleOutputCP,
    GetConsoleScreenBufferInfo, GetStdHandle, ReadConsoleInputW, SetConsoleCP, SetConsoleMode,
    SetConsoleOutputCP, CONSOLE_MODE, CONSOLE_SCREEN_BUFFER_INFO, DISABLE_NEWLINE_AUTO_RETURN,
    ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_PROCESSED_OUTPUT,
    ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, ENABLE_WINDOW_INPUT,
    INPUT_RECORD, KEY_EVENT, KEY_EVENT_RECORD, LEFT_CTRL_PRESSED, RIGHT_CTRL_PRESSED, STD_HANDLE,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, WINDOW_BUFFER_SIZE_EVENT,
};
use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};

use super::{Stream, Wait};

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
        | ENABLE_VIRTUAL_TERMINAL_INPUT
        | ENABLE_WINDOW_INPUT;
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
        // A late answer of the terminal must not end up on the command line.
        FlushConsoleInputBuffer(hin);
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

pub(crate) fn cell_pixels() -> Option<(u16, u16)> {
    None // the console does not know what the terminal draws; it is asked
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

/// Turns the UTF-16 units of key records into UTF-8 bytes. Units come one by
/// one, bytes leave as there is room.
#[derive(Debug)]
struct Decoder {
    /// First half of a character in two units.
    high: Option<u16>,
    /// Bytes that did not fit in the last read.
    ready: Vec<u8>,
}

static DECODER: Mutex<Decoder> = Mutex::new(Decoder {
    high: None,
    ready: Vec::new(),
});

impl Decoder {
    fn push(&mut self, unit: u16) {
        let units = [self.high.take(), Some(unit)];
        for c in char::decode_utf16(units.into_iter().flatten()) {
            match c {
                Ok(c) => {
                    let mut utf8 = [0; 4];
                    self.ready.extend(c.encode_utf8(&mut utf8).bytes());
                }
                // Wait for the second half; drop anything else.
                Err(e) if (0xD800..0xDC00).contains(&e.unpaired_surrogate()) => {
                    self.high = Some(e.unpaired_surrogate());
                }
                Err(_) => {}
            }
        }
    }

    fn take(&mut self, buf: &mut [u8]) -> usize {
        let n = self.ready.len().min(buf.len());
        buf[..n].copy_from_slice(&self.ready[..n]);
        self.ready.drain(..n);
        n
    }
}

fn push_key(decoder: &mut Decoder, key: &KEY_EVENT_RECORD) {
    const VK_MENU: u16 = 0x12;
    const VK_SPACE: u16 = 0x20;
    // SAFETY: both fields of the union are plain integers.
    let unit = unsafe { key.uChar.UnicodeChar };
    let pressed = key.bKeyDown != 0;
    let ctrl = key.dwControlKeyState & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0;
    let typed = match unit {
        // Only a key without a character, except this one.
        0 => pressed && ctrl && key.wVirtualKeyCode == VK_SPACE,
        // A character composed with Alt and the keypad comes when Alt is let go.
        _ => pressed || key.wVirtualKeyCode == VK_MENU,
    };
    if typed {
        for _ in 0..key.wRepeatCount.max(1) {
            decoder.push(unit);
        }
    }
}

pub(crate) fn wait_input(buf: &mut [u8], timeout: Option<Duration>) -> io::Result<Wait> {
    let mut decoder = DECODER.lock().unwrap_or_else(|p| p.into_inner());
    if !decoder.ready.is_empty() {
        return Ok(Wait::Bytes(decoder.take(buf)));
    }
    let handle = std_handle(STD_INPUT_HANDLE)?;
    let ms = timeout.map_or(INFINITE, |d| {
        d.as_millis().min(u128::from(INFINITE - 1)) as u32
    });
    // SAFETY: valid console input handle.
    match unsafe { WaitForSingleObject(handle, ms) } {
        WAIT_OBJECT_0 => {}
        WAIT_TIMEOUT => return Ok(Wait::Quiet),
        _ => return Err(io::Error::last_os_error()),
    }
    // SAFETY: `INPUT_RECORD` is POD; zeroing is a valid start.
    let mut records: [INPUT_RECORD; 128] = unsafe { std::mem::zeroed() };
    let mut count = 0;
    // SAFETY: valid handle; `records` is valid for its length; `count` is a
    // valid out-pointer. Something is there, so this does not wait.
    let ok = unsafe {
        ReadConsoleInputW(
            handle,
            records.as_mut_ptr(),
            records.len() as u32,
            &mut count,
        )
    };
    if ok == 0 {
        return Ok(Wait::Closed);
    }
    let mut resized = false;
    for record in &records[..count as usize] {
        match u32::from(record.EventType) {
            // SAFETY: the type says which field of the union is valid.
            KEY_EVENT => push_key(&mut decoder, unsafe { &record.Event.KeyEvent }),
            WINDOW_BUFFER_SIZE_EVENT => resized = true,
            _ => {}
        }
    }
    Ok(if resized {
        Wait::Resized // the keys, if any, come with the next call
    } else if decoder.ready.is_empty() {
        Wait::Quiet // only modifiers, or keys let go
    } else {
        Wait::Bytes(decoder.take(buf))
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_become_utf8_whatever_the_room() {
        let mut d = Decoder {
            high: None,
            ready: Vec::new(),
        };
        for unit in "aé日🎉".encode_utf16() {
            d.push(unit);
        }
        let mut out = Vec::new();
        let mut buf = [0; 3];
        while let n @ 1.. = d.take(&mut buf) {
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(out, "aé日🎉".as_bytes());
        // Halves without their other half are dropped, not what follows.
        for unit in [0xD83C, 0x61, 0xDF89, 0x62] {
            d.push(unit);
        }
        assert_eq!(d.ready, b"ab");
    }
}
