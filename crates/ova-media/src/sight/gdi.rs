//! Screens and windows under Windows (docs/DECISIONS.md, ADR-0036).
//!
//! Through GDI, the oldest way: it works everywhere, asks for nothing and draws no
//! frame around what is shown. Fast enough for the few pictures a second a screen
//! needs. What did not change is not passed on.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors,
    GdiFlush, GetDC, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO,
    MONITORINFOEXW, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, EnumWindows, GetCursorInfo, GetIconInfo, GetSystemMetrics, GetWindow,
    GetWindowLongW, GetWindowRect, GetWindowTextW, IsHungAppWindow, IsIconic, IsWindow,
    IsWindowVisible, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, GWL_EXSTYLE, GW_OWNER, HICON, ICONINFO,
    MONITORINFOF_PRIMARY, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, WS_EX_TOOLWINDOW,
};

use super::place::{title, Place};
use super::{Film, Wish};
use crate::video::{Layout, Raw};
use crate::{Device, MediaError};

/// More windows than that are not worth a choice.
const MOST_WINDOWS: usize = 40;

/// Draw windows whole, even what the graphics card made.
const WHOLE: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);

/// How long nothing may be seen before giving up. Afterwards, there may be nothing for
/// as long as it takes: the session is locked, for instance.
const BLIND: Duration = Duration::from_secs(3);

/// While this lives, this thread sees the real pixels: programs that do not ask see
/// smaller ones on screens with very fine ones.
struct TruePixels(DPI_AWARENESS_CONTEXT);

impl TruePixels {
    fn new() -> Self {
        // SAFETY: no pointer; only changes this thread.
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for TruePixels {
    fn drop(&mut self) {
        // SAFETY: as above, with what was there before.
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

/// A rectangle of the desktop, which may be left of or above the main monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Area {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl From<RECT> for Area {
    fn from(r: RECT) -> Self {
        Self {
            x: r.left,
            y: r.top,
            w: r.right.saturating_sub(r.left),
            h: r.bottom.saturating_sub(r.top),
        }
    }
}

struct Monitor {
    name: String,
    area: Area,
    main: bool,
}

/// The monitors, the main one first.
fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, all: LPARAM) -> BOOL {
        // SAFETY: the pointer given below, valid until the enumeration ends.
        unsafe { (*(all.0 as *mut Vec<HMONITOR>)).push(m) };
        true.into()
    }
    let mut all: Vec<HMONITOR> = Vec::new();
    let about = |m: &HMONITOR| {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: the size says that there is room for the larger structure.
        let told = unsafe { GetMonitorInfoW(*m, (&raw mut info).cast::<MONITORINFO>()) };
        told.as_bool().then(|| Monitor {
            name: text(&info.szDevice),
            area: info.monitorInfo.rcMonitor.into(),
            main: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        })
    };
    // SAFETY: `each` only uses the pointer during this call.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM(&raw mut all as isize)) };
    let mut all: Vec<Monitor> = all.iter().filter_map(about).collect();
    all.sort_by_key(|m| !m.main);
    all
}

fn text(units: &[u16]) -> String {
    let end = units.iter().position(|u| *u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// Titles of the windows the user can see, the last one used first.
fn windows() -> Vec<(HWND, String)> {
    unsafe extern "system" fn each(w: HWND, all: LPARAM) -> BOOL {
        // SAFETY: the pointer given below, valid until the enumeration ends.
        unsafe { (*(all.0 as *mut Vec<HWND>)).push(w) };
        true.into()
    }
    let mut all: Vec<HWND> = Vec::new();
    // SAFETY: `each` only uses the pointer during this call.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut all as isize)) };
    let titled = |w: HWND| {
        let mut name = [0u16; 256];
        // SAFETY: questions about a window, which answer no if it is gone.
        let (shown, length) = unsafe {
            let small = GetWindowLongW(w, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
            let owned = GetWindow(w, GW_OWNER).is_ok();
            let shown = IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool();
            (shown && !small && !owned, GetWindowTextW(w, &mut name))
        };
        let shown = shown && !is_cloaked(w) && length > 0;
        shown.then(|| title(&text(&name))).flatten().map(|t| (w, t))
    };
    // The desktop itself is a window with a name.
    let found = all.into_iter().filter_map(titled);
    found
        .filter(|(_, t)| t != "Program Manager")
        .take(MOST_WINDOWS)
        .collect()
}

/// Some windows exist without being anywhere: on another virtual desktop, say.
fn is_cloaked(window: HWND) -> bool {
    let mut cloaked = 0u32;
    let (to, size) = ((&raw mut cloaked).cast::<c_void>(), size_of::<u32>() as u32);
    // SAFETY: there is room for the number asked for.
    let told = unsafe { DwmGetWindowAttribute(window, DWMWA_CLOAKED, to, size) };
    told.is_ok() && cloaked != 0
}

pub fn screens() -> Vec<Device> {
    let _pixels = TruePixels::new();
    let monitors = monitors();
    let device = |place: Place, name: String| Device {
        id: place.id(),
        name,
    };
    let mut all = Vec::new();
    if monitors.len() > 1 {
        all.push(device(Place::All, "Tous les écrans".into()));
    }
    for (i, Monitor { name, area, .. }) in monitors.iter().enumerate() {
        let label = if monitors.len() == 1 {
            format!("Tout l'écran · {} × {}", area.w, area.h)
        } else {
            format!("Écran {} · {} × {}", i + 1, area.w, area.h)
        };
        all.push(device(Place::Monitor(name.clone()), label));
    }
    all.extend(windows().into_iter().map(|(w, title)| {
        let place = Place::Window(w.0 as usize as u64);
        device(place, format!("Fenêtre : {title}"))
    }));
    all
}

/// Memory in which the system draws.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    before: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl Canvas {
    fn new(w: i32, h: i32) -> Option<Self> {
        if !(1..=32_768).contains(&w) || !(1..=32_768).contains(&h) {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                // Upside down otherwise.
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: everything made here is checked, then freed with the canvas.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let mut bits = std::ptr::null_mut();
            let made = CreateDIBSection(
                Some(dc),
                &raw const info,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            );
            let Some(bitmap) = made.ok().filter(|_| !bits.is_null()) else {
                let _ = DeleteDC(dc);
                return None;
            };
            Some(Self {
                dc,
                bitmap,
                before: SelectObject(dc, bitmap.into()),
                bits: bits.cast(),
                w,
                h,
            })
        }
    }

    /// Four bytes per pixel, row by row.
    fn pixels(&mut self) -> &[u8] {
        let length = self.w as usize * self.h as usize * 4;
        // SAFETY: the memory of a bitmap of that size, which lives as long as `self`.
        // Nothing is being drawn in it once flushed, and drawing takes `&mut self`.
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts(self.bits, length)
        }
    }

    /// Copy a part of the desktop. Returns whether it could be seen.
    fn copy_desktop(&mut self, area: Area) -> bool {
        // SAFETY: the desktop's context is released right after.
        unsafe {
            let desktop = GetDC(None);
            if desktop.is_invalid() {
                return false;
            }
            let rop = SRCCOPY | CAPTUREBLT;
            let (w, h) = (area.w, area.h);
            let done = BitBlt(self.dc, 0, 0, w, h, Some(desktop), area.x, area.y, rop);
            ReleaseDC(None, desktop);
            done.is_ok()
        }
    }

    /// Have a window draw itself, whatever is in front of it. Not if its program does
    /// not answer: that would wait for it.
    fn copy_window(&mut self, window: HWND) -> bool {
        // SAFETY: a window that is gone draws nothing.
        unsafe {
            !IsHungAppWindow(window).as_bool() && PrintWindow(window, self.dc, WHOLE).as_bool()
        }
    }

    /// Draw the pointer, which is not part of the pixels.
    fn draw_pointer(&mut self, area: Area) {
        let mut cursor = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: the structure says its size. The two bitmaps that come with the
        // description of the pointer are ours to free.
        unsafe {
            if GetCursorInfo(&mut cursor).is_err() || cursor.flags != CURSOR_SHOWING {
                return;
            }
            let icon = HICON(cursor.hCursor.0);
            let mut about = ICONINFO::default();
            if GetIconInfo(icon, &mut about).is_err() {
                return;
            }
            for bitmap in [about.hbmMask, about.hbmColor] {
                if !bitmap.is_invalid() {
                    let _ = DeleteObject(bitmap.into());
                }
            }
            let x = cursor.ptScreenPos.x - about.xHotspot as i32 - area.x;
            let y = cursor.ptScreenPos.y - about.yHotspot as i32 - area.y;
            let _ = DrawIconEx(self.dc, x, y, icon, 0, 0, 0, None, DI_NORMAL);
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: made by `new`, and used by nobody else.
        unsafe {
            SelectObject(self.dc, self.before);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Something being filmed.
struct Filming {
    place: Place,
    canvas: Option<Canvas>,
    last: Vec<u8>,
    next: Instant,
    period: Duration,
    begun: Instant,
    seen: bool,
    _pixels: TruePixels,
}

pub fn film(id: &str, wish: Wish) -> Result<Box<dyn Film>, MediaError> {
    let place = Place::parse(id).ok_or_else(|| MediaError::Device("écran inconnu".into()))?;
    Ok(Box::new(Filming {
        place,
        canvas: None,
        last: Vec::new(),
        next: Instant::now(),
        period: Duration::from_secs(1) / wish.rate.max(1),
        begun: Instant::now(),
        seen: false,
        _pixels: TruePixels::new(),
    }))
}

impl Filming {
    /// Where the pixels are, now: windows move, and screens change size. `None` if
    /// there is nothing to see for the moment.
    fn area(&self) -> Result<Option<Area>, MediaError> {
        let gone = || MediaError::Device(self.place.gone().into());
        match &self.place {
            Place::All => {
                let at = [
                    SM_XVIRTUALSCREEN,
                    SM_YVIRTUALSCREEN,
                    SM_CXVIRTUALSCREEN,
                    SM_CYVIRTUALSCREEN,
                ];
                // SAFETY: only numbers.
                let [x, y, w, h] = at.map(|which| unsafe { GetSystemMetrics(which) });
                Ok(Some(Area { x, y, w, h }))
            }
            Place::Monitor(name) => {
                let found = monitors().into_iter().find(|m| m.name == *name);
                found.map(|m| Some(m.area)).ok_or_else(gone)
            }
            Place::Window(id) => {
                let window = handle(*id);
                let mut area = RECT::default();
                // SAFETY: questions about a window, which answer no if it is gone.
                unsafe {
                    if !IsWindow(Some(window)).as_bool() {
                        return Err(gone());
                    }
                    let away = IsIconic(window).as_bool() || !IsWindowVisible(window).as_bool();
                    let told = GetWindowRect(window, &mut area).is_ok();
                    Ok((told && !away).then(|| area.into()))
                }
            }
        }
    }

    /// The part of a window that can be seen: it has invisible borders.
    fn visible(window: HWND, whole: Area) -> Area {
        let mut seen = RECT::default();
        let (to, size) = ((&raw mut seen).cast::<c_void>(), size_of::<RECT>() as u32);
        // SAFETY: there is room for the rectangle asked for.
        let told = unsafe { DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, to, size) };
        let seen = Area::from(seen);
        let inside = seen.x >= whole.x
            && seen.y >= whole.y
            && seen.x + seen.w <= whole.x + whole.w
            && seen.y + seen.h <= whole.y + whole.h;
        if told.is_ok() && inside && seen.w > 1 && seen.h > 1 {
            seen
        } else {
            whole
        }
    }

    fn take(&mut self, seen: &mut dyn FnMut(&Raw<'_>)) -> Result<bool, MediaError> {
        let Some(area) = self.area()?.filter(|a| a.w > 1 && a.h > 1) else {
            return Ok(false);
        };
        let same = |c: &Canvas| (c.w, c.h) == (area.w, area.h);
        if !self.canvas.as_ref().is_some_and(same) {
            self.canvas = None;
            self.canvas = Canvas::new(area.w, area.h);
        }
        let Some(canvas) = &mut self.canvas else {
            return Ok(false);
        };
        let (done, part) = match self.place {
            Place::Window(id) => {
                let window = handle(id);
                (canvas.copy_window(window), Self::visible(window, area))
            }
            _ => (canvas.copy_desktop(area), area),
        };
        if !done {
            return Ok(false);
        }
        canvas.draw_pointer(area);
        let stride = area.w as usize * 4;
        let start = (part.y - area.y) as usize * stride + (part.x - area.x) as usize * 4;
        let pixels = &canvas.pixels()[start..];
        let length = (stride * (part.h as usize - 1) + part.w as usize * 4).min(pixels.len());
        let pixels = &pixels[..length];
        self.seen = true;
        if *pixels == *self.last {
            return Ok(false);
        }
        let raw = Raw {
            layout: Layout::Bgrx,
            width: part.w as u32,
            height: part.h as u32,
            stride,
            data: pixels,
        };
        let sound = raw.is_sound();
        if sound {
            seen(&raw);
        }
        self.last.clear();
        self.last.extend_from_slice(pixels);
        Ok(sound)
    }
}

fn handle(id: u64) -> HWND {
    HWND(id as usize as *mut c_void)
}

impl Film for Filming {
    fn next(
        &mut self,
        patience: Duration,
        seen: &mut dyn FnMut(&Raw<'_>),
    ) -> Result<bool, MediaError> {
        let wait = self.next.saturating_duration_since(Instant::now());
        std::thread::sleep(wait.min(patience));
        if wait > patience {
            return Ok(false);
        }
        self.next = (self.next + self.period).max(Instant::now());
        let given = self.take(seen)?;
        if !self.seen && self.begun.elapsed() > BLIND {
            let why = "Windows ne laisse pas voir cet écran";
            return Err(MediaError::Device(why.into()));
        }
        Ok(given)
    }

    fn set_rate(&mut self, rate: u32) {
        self.period = Duration::from_secs(1) / rate.max(1);
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::WPARAM;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, LoadCursorW, PostMessageW,
        SetCursor, SetCursorPos, SetForegroundWindow, SetWindowPos, ShowWindow, IDC_ARROW, MSG,
        SWP_NOMOVE, SWP_NOZORDER, SW_MINIMIZE, SW_RESTORE, WINDOW_EX_STYLE, WM_APP,
        WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };

    use super::*;

    #[test]
    fn what_is_drawn_is_read() {
        let mut canvas = Canvas::new(30, 20).unwrap();
        assert!(canvas.pixels().iter().all(|v| *v == 0));
        assert_eq!(canvas.pixels().len(), 30 * 20 * 4);
        assert!(Canvas::new(0, 10).is_none());
        assert!(Canvas::new(10, 1 << 20).is_none());
    }

    /// A window of ours, which this can close.
    struct Window(HWND, Option<std::thread::JoinHandle<()>>);

    impl Window {
        fn open(title: &str, area: Area) -> Self {
            let (give, take) = std::sync::mpsc::channel();
            let title = windows::core::HSTRING::from(title);
            let thread = std::thread::spawn(move || {
                // SAFETY: an ordinary window, whose messages are handled here until it
                // is closed.
                unsafe {
                    let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
                    let Area { x, y, w, h } = area;
                    let plain = WINDOW_EX_STYLE(0);
                    let kind = windows::core::w!("STATIC");
                    let window = CreateWindowExW(
                        plain, kind, &title, style, x, y, w, h, None, None, None, None,
                    );
                    let _ = SetForegroundWindow(*window.as_ref().unwrap());
                    SetCursor(Some(LoadCursorW(None, IDC_ARROW).unwrap()));
                    give.send(window.unwrap().0 as usize).unwrap();
                    let mut message = MSG::default();
                    while GetMessageW(&mut message, None, 0, 0).as_bool() {
                        if message.message == WM_APP {
                            let _ = DestroyWindow(message.hwnd);
                            break;
                        }
                        DispatchMessageW(&message);
                    }
                }
            });
            Self(HWND(take.recv().unwrap() as *mut c_void), Some(thread))
        }

        fn close(&mut self) {
            // SAFETY: asks the thread above, which still has the window.
            unsafe { PostMessageW(Some(self.0), WM_APP, WPARAM(0), LPARAM(0)).unwrap() };
            self.1.take().unwrap().join().unwrap();
        }
    }

    #[test]
    #[ignore = "needs a screen made for tests"]
    fn a_window_is_filmed_until_it_closes() {
        let area = Area {
            x: 60,
            y: 40,
            w: 400,
            h: 300,
        };
        let mut window = Window::open("Une fenêtre", area);
        let id = Place::Window(window.0 .0 as usize as u64).id();
        let listed = screens().into_iter().find(|d| d.id == id);
        assert_eq!(listed.unwrap().name, "Fenêtre : Une fenêtre");

        let wish = Wish {
            size: (640, 360),
            rate: 1000,
        };
        let mut film = film(&id, wish).unwrap();
        let mut size = (0, 0);
        let mut light = 0;
        let mut next = |film: &mut dyn Film| {
            film.next(Duration::from_millis(50), &mut |raw| {
                size = (raw.width, raw.height);
                light = raw.data.iter().filter(|v| **v > 0x80).count() * 100 / raw.data.len();
            })
        };
        assert!(next(&mut *film).unwrap());
        // Nothing moves.
        assert!(!next(&mut *film).unwrap());
        // SAFETY: the window is still there.
        let _ = unsafe { ShowWindow(window.0, SW_MINIMIZE) };
        assert!(!next(&mut *film).unwrap());
        // SAFETY: as above.
        let _ = unsafe { ShowWindow(window.0, SW_RESTORE) };
        let (flags, w, h) = (SWP_NOMOVE | SWP_NOZORDER, 500, 350);
        // SAFETY: as above.
        unsafe { SetWindowPos(window.0, None, 0, 0, w, h, flags).unwrap() };
        assert!(next(&mut *film).unwrap());
        window.close();
        let end = next(&mut *film).unwrap_err().to_string();
        assert!(end.contains("cette fenêtre a été fermée"), "{end}");
        assert!(size.0 > 470 && size.0 <= 500, "{size:?}");
        assert!(size.1 > 320 && size.1 <= 350, "{size:?}");
        assert!(light > 50, "{light} %");
    }

    #[test]
    #[ignore = "needs a screen made for tests"]
    fn the_pointer_is_drawn_where_it_is() {
        let area = Area {
            x: 60,
            y: 40,
            w: 400,
            h: 300,
        };
        let mut window = Window::open("Dessous", area);
        // SAFETY: only numbers.
        unsafe { SetCursorPos(area.x + 200, area.y + 100).unwrap() };
        std::thread::sleep(Duration::from_millis(300));
        let mut canvas = Canvas::new(area.w, area.h).unwrap();
        canvas.draw_pointer(area);
        window.close();
        let width = area.w as usize;
        let drawn = canvas.pixels().as_chunks::<4>().0.iter().enumerate();
        let drawn = drawn.filter(|(_, pixel)| pixel[..3] != [0; 3]);
        let at: Vec<_> = drawn.map(|(i, _)| (i % width, i / width)).collect();
        assert!(at.len() > 20, "{at:?}");
        let near = |(x, y): &(usize, usize)| x.abs_diff(210) < 40 && y.abs_diff(110) < 40;
        assert!(at.iter().all(near), "{at:?}");
    }

    #[test]
    fn a_window_that_is_gone() {
        let wish = Wish {
            size: (640, 360),
            rate: 10,
        };
        let mut film = film(&Place::Window(0x7FFF_FFF0).id(), wish).unwrap();
        let next = film.next(Duration::ZERO, &mut |_| {});
        assert!(next.unwrap_err().to_string().contains("fermée"));
        assert!(super::film("n'importe quoi", wish).is_err());
    }
}
