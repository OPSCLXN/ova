//! Screens and windows under X11 (docs/DECISIONS.md, ADR-0036).
//!
//! The server is asked for the pixels a few times a second. What did not change is
//! not passed on.

use std::time::{Duration, Instant};

use x11rb::connection::{Connection, RequestConnection};
use x11rb::errors::ReplyError;
use x11rb::protocol::composite::{self, ConnectionExt as _, Redirect};
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, Drawable, ImageFormat, ImageOrder, MapState, Pixmap, Window,
};
use x11rb::protocol::ErrorKind;
use x11rb::rust_connection::RustConnection;

use super::place::{title, Place};
use super::{Film, Wish};
use crate::video::{Layout, Raw};
use crate::{Device, MediaError};

/// More windows than that are not worth a choice.
const MOST_WINDOWS: usize = 40;

/// Whether there is an X server to talk to.
pub fn is_there() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty())
}

fn failed(e: impl std::fmt::Display) -> MediaError {
    MediaError::Device(format!("le serveur X ne répond pas comme prévu ({e})"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Area {
    x: i16,
    y: i16,
    w: u16,
    h: u16,
}

struct Session {
    x: RustConnection,
    root: Window,
    layout: Layout,
    has_cursor: bool,
}

impl Session {
    fn open() -> Result<Self, MediaError> {
        let (x, number) = x11rb::connect(None)
            .map_err(|e| MediaError::Device(format!("serveur X injoignable ({e})")))?;
        let setup = x.setup();
        let screen = &setup.roots[number];
        let (root, visual) = (screen.root, screen.root_visual);
        let visuals = screen.allowed_depths.iter().flat_map(|d| &d.visuals);
        let masks = visuals
            .filter(|v| v.visual_id == visual)
            .map(|v| (v.red_mask, v.green_mask, v.blue_mask))
            .next();
        let bits = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == screen.root_depth)
            .map(|f| f.bits_per_pixel);
        let layout = match (bits, masks, setup.image_byte_order) {
            (Some(32), Some((0xFF_0000, 0xFF00, 0xFF)), ImageOrder::LSB_FIRST) => Layout::Bgrx,
            (Some(32), Some((0xFF, 0xFF00, 0xFF_0000)), ImageOrder::LSB_FIRST) => Layout::Rgbx,
            _ => {
                let why = "les couleurs de cet écran sont codées d'une façon inconnue";
                return Err(MediaError::Device(why.into()));
            }
        };
        let has = |name| matches!(x.extension_information(name), Ok(Some(_)));
        let has_cursor = has(xfixes::X11_EXTENSION_NAME)
            && x.xfixes_query_version(4, 0)
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some();
        Ok(Self {
            x,
            root,
            layout,
            has_cursor,
        })
    }

    fn has(&self, extension: &'static str) -> bool {
        matches!(self.x.extension_information(extension), Ok(Some(_)))
    }

    /// Names and places of the monitors, the main one first.
    fn monitors(&self) -> Result<Vec<(String, Area)>, MediaError> {
        if !self.has(randr::X11_EXTENSION_NAME) {
            return Ok(Vec::new());
        }
        let ask = self.x.randr_get_monitors(self.root, true).map_err(failed)?;
        // Very old servers have none to tell.
        let Ok(mut answer) = ask.reply() else {
            return Ok(Vec::new());
        };
        answer.monitors.sort_by_key(|m| !m.primary);
        let mut all = Vec::new();
        for m in &answer.monitors {
            let name = self.x.get_atom_name(m.name).map_err(failed)?;
            let name = name.reply().map_err(failed)?.name;
            let area = Area {
                x: m.x,
                y: m.y,
                w: m.width,
                h: m.height,
            };
            all.push((String::from_utf8_lossy(&name).into_owned(), area));
        }
        Ok(all)
    }

    fn atom(&self, name: &str) -> Option<u32> {
        let ask = self.x.intern_atom(true, name.as_bytes()).ok()?;
        ask.reply().ok().map(|a| a.atom).filter(|a| *a != 0)
    }

    /// Titles of the windows the user can see, the last one used first.
    fn windows(&self) -> Vec<(Window, String)> {
        let list = ["_NET_CLIENT_LIST_STACKING", "_NET_CLIENT_LIST"];
        let list = list.iter().find_map(|name| {
            let atom = self.atom(name)?;
            let kind = AtomEnum::WINDOW;
            let ask = self.x.get_property(false, self.root, atom, kind, 0, 4096);
            let answer = ask.ok()?.reply().ok()?;
            let windows: Vec<Window> = answer.value32()?.collect();
            Some(windows)
        });
        let titled = |window: Window| {
            let state = self.x.get_window_attributes(window).ok()?.reply().ok()?;
            if state.map_state != MapState::VIEWABLE {
                return None;
            }
            let title = self.title(window)?;
            Some((window, title))
        };
        let list = list.unwrap_or_default().into_iter().rev();
        list.filter_map(titled).take(MOST_WINDOWS).collect()
    }

    fn title(&self, window: Window) -> Option<String> {
        let names = [
            (self.atom("_NET_WM_NAME"), self.atom("UTF8_STRING")),
            (
                Some(AtomEnum::WM_NAME.into()),
                Some(AtomEnum::STRING.into()),
            ),
        ];
        names.into_iter().find_map(|(name, kind)| {
            let ask = self.x.get_property(false, window, name?, kind?, 0, 256);
            let text = ask.ok()?.reply().ok()?.value;
            title(&String::from_utf8_lossy(&text))
        })
    }

    /// Pixels of a part of something.
    fn take(&self, from: Drawable, area: Area) -> Result<Vec<u8>, ReplyError> {
        let Area { x, y, w, h } = area;
        let ask = self
            .x
            .get_image(ImageFormat::Z_PIXMAP, from, x, y, w, h, !0)?;
        Ok(ask.reply()?.data)
    }

    /// Draw the pointer, which is not part of the pixels.
    fn draw_pointer(&self, picture: &mut [u8], area: Area) {
        if !self.has_cursor {
            return;
        }
        let ask = self.x.xfixes_get_cursor_image().ok();
        let Some(c) = ask.and_then(|a| a.reply().ok()) else {
            return;
        };
        let left = i32::from(c.x) - i32::from(c.xhot) - i32::from(area.x);
        let top = i32::from(c.y) - i32::from(c.yhot) - i32::from(area.y);
        blend(
            (picture, area.w.into(), area.h.into()),
            (&c.cursor_image, c.width.into()),
            (left, top),
            self.layout == Layout::Bgrx,
        );
    }
}

/// Lay a small picture, whose colours already take its transparency into account,
/// over a large one.
fn blend(
    (picture, w, h): (&mut [u8], usize, usize),
    (small, small_w): (&[u32], usize),
    (left, top): (i32, i32),
    blue_first: bool,
) {
    let place = |at: usize, first: i32, most: usize| {
        let at = usize::try_from(i32::try_from(at).ok()? + first).ok()?;
        (at < most).then_some(at)
    };
    for (row, line) in small.chunks(small_w.max(1)).enumerate() {
        let Some(y) = place(row, top, h) else {
            continue;
        };
        for (column, pixel) in line.iter().enumerate() {
            let Some(x) = place(column, left, w) else {
                continue;
            };
            let [b, g, r, alpha] = pixel.to_le_bytes();
            let over = if blue_first { [b, g, r] } else { [r, g, b] };
            let Some(under) = picture
                .get_mut((y * w + x) * 4..)
                .and_then(|p| p.get_mut(..3))
            else {
                continue;
            };
            for (u, o) in under.iter_mut().zip(over) {
                let kept = u32::from(*u) * u32::from(255 - alpha) / 255;
                *u = (kept as u8).saturating_add(o);
            }
        }
    }
}

pub fn screens() -> Result<Vec<Device>, MediaError> {
    let session = Session::open()?;
    let monitors = session.monitors()?;
    let device = |place: Place, name: String| Device {
        id: place.id(),
        name,
    };
    let mut all = Vec::new();
    if monitors.len() != 1 {
        all.push(device(Place::All, "Tout l'écran".into()));
    }
    for (name, area) in &monitors {
        let label = if monitors.len() == 1 {
            format!("Tout l'écran · {} × {}", area.w, area.h)
        } else {
            format!("Écran {name} · {} × {}", area.w, area.h)
        };
        all.push(device(Place::Monitor(name.clone()), label));
    }
    // Without this, a window would show those in front of it.
    if session.has(composite::X11_EXTENSION_NAME) {
        let windows = session.windows().into_iter();
        all.extend(
            windows
                .map(|(id, title)| device(Place::Window(id.into()), format!("Fenêtre : {title}"))),
        );
    }
    Ok(all)
}

/// Something being filmed.
struct Filming {
    session: Session,
    place: Place,
    /// What a window looks like, whatever is in front of it, and its size.
    kept: Option<(Pixmap, Area)>,
    last: Vec<u8>,
    next: Instant,
    period: Duration,
}

pub fn film(id: &str, wish: Wish) -> Result<Box<dyn Film>, MediaError> {
    let place = Place::parse(id).ok_or_else(|| MediaError::Device("écran inconnu".into()))?;
    let session = Session::open()?;
    if let Place::Window(window) = place {
        let window = window as Window;
        let version = session.x.composite_query_version(0, 4).map_err(failed)?;
        version.reply().map_err(failed)?;
        let keep = session
            .x
            .composite_redirect_window(window, Redirect::AUTOMATIC)
            .map_err(failed)?;
        keep.check()
            .map_err(|_| MediaError::Device(place.gone().into()))?;
    }
    Ok(Box::new(Filming {
        session,
        place,
        kept: None,
        last: Vec::new(),
        next: Instant::now(),
        period: Duration::from_secs(1) / wish.rate.max(1),
    }))
}

impl Filming {
    /// Where the pixels are, now: windows move, and screens change size.
    fn area(&self) -> Result<Option<Area>, MediaError> {
        let x = &self.session.x;
        let gone = || MediaError::Device(self.place.gone().into());
        match &self.place {
            Place::All => {
                let ask = x.get_geometry(self.session.root).map_err(failed)?;
                let g = ask.reply().map_err(failed)?;
                Ok(Some(Area {
                    x: 0,
                    y: 0,
                    w: g.width,
                    h: g.height,
                }))
            }
            Place::Monitor(name) => {
                let monitors = self.session.monitors()?;
                let found = monitors.into_iter().find(|(n, _)| n == name);
                found.map(|(_, area)| Some(area)).ok_or_else(gone)
            }
            Place::Window(window) => {
                let window = &(*window as Window);
                let state = x.get_window_attributes(*window).map_err(failed)?;
                let size = x.get_geometry(*window).map_err(failed)?;
                let root = self.session.root;
                let corner = x
                    .translate_coordinates(*window, root, 0, 0)
                    .map_err(failed)?;
                let (Ok(state), Ok(size), Ok(corner)) =
                    (state.reply(), size.reply(), corner.reply())
                else {
                    return Err(gone());
                };
                // Put away, it has no picture; it will when it is back.
                let shown = state.map_state == MapState::VIEWABLE;
                Ok(shown.then_some(Area {
                    x: corner.dst_x,
                    y: corner.dst_y,
                    w: size.width,
                    h: size.height,
                }))
            }
        }
    }

    /// The pixels, right now. `None` if there are none for the moment.
    fn take(&mut self) -> Result<Option<(Vec<u8>, Area)>, MediaError> {
        let Some(area) = self.area()? else {
            self.release();
            return Ok(None);
        };
        let taken = match self.place {
            Place::Window(window) => {
                let window = window as Window;
                let same = |a: &Area| (a.w, a.h) == (area.w, area.h);
                if !self.kept.is_some_and(|(_, a)| same(&a)) {
                    self.release();
                    let id = self.session.x.generate_id().map_err(failed)?;
                    let name = self.session.x.composite_name_window_pixmap(window, id);
                    if name.map_err(failed)?.check().is_err() {
                        return Ok(None); // just put away
                    }
                    self.kept = Some((id, area));
                }
                let Some((pixmap, _)) = self.kept else {
                    return Ok(None);
                };
                self.session.take(pixmap, Area { x: 0, y: 0, ..area })
            }
            _ => self.session.take(self.session.root, area),
        };
        match taken {
            Ok(mut data) => {
                self.session.draw_pointer(&mut data, area);
                Ok(Some((data, area)))
            }
            // Its size changed in between: next time.
            Err(ReplyError::X11Error(e))
                if matches!(e.error_kind, ErrorKind::Match | ErrorKind::Drawable) =>
            {
                self.release();
                Ok(None)
            }
            Err(e) => Err(failed(e)),
        }
    }

    fn release(&mut self) {
        if let Some((pixmap, _)) = self.kept.take() {
            let _ = self.session.x.free_pixmap(pixmap);
        }
    }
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
        let Some((data, area)) = self.take()? else {
            return Ok(false);
        };
        if data == self.last {
            return Ok(false);
        }
        let raw = Raw {
            layout: self.session.layout,
            width: area.w.into(),
            height: area.h.into(),
            stride: usize::from(area.w) * 4,
            data: &data,
        };
        let sound = raw.is_sound();
        if sound {
            seen(&raw);
        }
        self.last = data;
        Ok(sound)
    }

    fn set_rate(&mut self, rate: u32) {
        self.period = Duration::from_secs(1) / rate.max(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pointer_is_drawn_even_at_the_edge() {
        // White, half transparent black, nothing.
        let pointer = [0xFFFF_FFFF, 0x8000_0000, 0, 0xFF00_00FF];
        let draw = |at| {
            let mut picture = vec![200; 4 * 4 * 4];
            blend((&mut picture, 4, 4), (&pointer, 2), at, true);
            picture
        };
        let picture = draw((1, 1));
        let at = |p: &[u8], x: usize, y: usize| [0, 1, 2].map(|i| p[(y * 4 + x) * 4 + i]);
        assert_eq!(at(&picture, 1, 1), [255; 3]);
        assert_eq!(at(&picture, 2, 1), [99; 3]);
        assert_eq!(at(&picture, 1, 2), [200; 3]);
        assert_eq!(at(&picture, 2, 2), [255, 0, 0], "blue comes first");
        assert_eq!(at(&draw((-1, -1)), 0, 0), [255, 0, 0]);
        assert_eq!(at(&draw((3, 3)), 3, 3), [255; 3]);
        assert!(draw((40, -40)).iter().all(|v| *v == 200));
    }
}
