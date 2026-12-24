//! Screens under Wayland (docs/DECISIONS.md, ADR-0036).
//!
//! Programs may not look at the screen there. The system does it for them, if the
//! user agrees: asked through its portal, it opens a window of its own where the user
//! chooses what to show, then hands the pictures over through PipeWire. It can stop
//! at any time, and so can the user, from the desktop.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::File;
use std::future::{poll_fn, Future};
use std::ops::Range;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::pin::Pin;
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures_core::Stream as _;
use kodecs_pipewire as pipewire;
use pipewire::buffer::Buffer;
use pipewire::context::ContextRc;
use pipewire::loop_::Timeout;
use pipewire::main_loop::MainLoopRc;
use pipewire::properties::properties;
use pipewire::spa::buffer::{ChunkFlags, DataType};
use pipewire::spa::meta::{MetaType, MetaVideoCrop};
use pipewire::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pipewire::spa::param::video::{VideoFormat, VideoInfoRaw};
use pipewire::spa::param::{ParamBuffers, ParamMeta, ParamType};
use pipewire::spa::pod::{object, property, Pod, PodBuf, Value};
use pipewire::spa::utils::{Direction, Fraction, Rectangle, SpaTypes};
use pipewire::stream::{StreamFlags, StreamListener, StreamRc, StreamState};
use zbus::message::Type;
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant, Variant};

use super::{Film, Wish, SYSTEM_ASKS};
use crate::video::{Layout, Raw};
use crate::{Device, MediaError};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SCREENCAST: &str = "org.freedesktop.portal.ScreenCast";

/// How long the system may take to answer, when it does not have to ask the user.
const PROMPT: Duration = Duration::from_secs(10);

/// The most pictures per second ever wanted of a screen.
const MOST_RATE: u32 = 15;

/// Pictures stop for a moment when their size changes. After that long, nobody makes
/// them any more.
const PAUSE: Duration = Duration::from_secs(5);

/// Looking whether the user stopped it is not needed at each picture.
const CHECK: Duration = Duration::from_millis(300);

/// Whether the desktop is a Wayland one.
pub fn is_there() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty())
}

pub fn screens() -> Vec<Device> {
    vec![Device {
        id: SYSTEM_ASKS.into(),
        name: "à choisir dans la fenêtre du système".into(),
    }]
}

pub fn film(wish: Wish) -> Result<Box<dyn Film>, MediaError> {
    if let Err(e) = pipewire::load() {
        tracing::info!("PipeWire : {e}");
        return Err(MediaError::Device(if cfg!(target_feature = "crt-static") {
            "cette version d'Ova ne peut pas montrer un écran sous Wayland : prenez celle pour \
             les distributions courantes (gnu)"
                .into()
        } else {
            "montrer un écran sous Wayland demande PipeWire, qui n'est pas installé".into()
        }));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    Ok(Box::new(Filming {
        step: Step::Asking(Box::pin(ask())),
        rate: wish.rate,
        checked: Instant::now(),
        runtime,
    }))
}

/// Something being filmed, or about to be.
struct Filming {
    step: Step,
    rate: u32,
    /// When the desktop was last asked whether it goes on.
    checked: Instant,
    /// Last, for the rest lives in it.
    runtime: tokio::runtime::Runtime,
}

enum Step {
    /// The user has the system's window before them.
    Asking(Pin<Box<dyn Future<Output = Result<Granted, MediaError>>>>),
    Filming(Pictures, Permission),
}

/// What the user agreed to show.
struct Granted {
    node: u32,
    pipewire: OwnedFd,
    permission: Permission,
}

/// Lasts as long as this does: the desktop shows that the screen is being filmed until
/// then.
struct Permission {
    closed: MessageStream,
    _bus: Connection,
}

impl Film for Filming {
    fn next(
        &mut self,
        patience: Duration,
        seen: &mut dyn FnMut(&Raw<'_>),
    ) -> Result<bool, MediaError> {
        match &mut self.step {
            Step::Asking(answer) => {
                let wait = async { tokio::time::timeout(patience, answer).await };
                let Ok(answer) = self.runtime.block_on(wait) else {
                    return Ok(false);
                };
                let granted = answer?;
                let pictures = Pictures::start(granted.pipewire, granted.node);
                let pictures = pictures.map_err(|e| {
                    MediaError::Device(format!("PipeWire ne donne pas l'écran ({e})"))
                })?;
                self.step = Step::Filming(pictures, granted.permission);
                Ok(false)
            }
            Step::Filming(pictures, permission) => {
                if self.checked.elapsed() > CHECK {
                    self.checked = Instant::now();
                    let closed = poll_fn(|cx| Pin::new(&mut permission.closed).poll_next(cx));
                    let wait = async {
                        let soon = Duration::from_millis(1);
                        tokio::time::timeout(soon, closed).await.is_ok()
                    };
                    if self.runtime.block_on(wait) {
                        return Err(MediaError::Device(
                            "le partage a été arrêté depuis votre bureau".into(),
                        ));
                    }
                }
                let period = Duration::from_secs(1) / self.rate.max(1);
                pictures.next(patience, period, seen)
            }
        }
    }

    fn set_rate(&mut self, rate: u32) {
        self.rate = rate;
    }
}

type Answer = HashMap<String, OwnedVariant>;
type Options<'a> = HashMap<&'a str, Variant<'a>>;

fn unavailable(e: &zbus::Error) -> MediaError {
    tracing::info!("portail : {e}");
    MediaError::Device(
        "votre bureau ne permet pas de montrer l'écran : il y manque « xdg-desktop-portal » et \
         son complément pour ce bureau (-gnome, -kde, -wlr, -hyprland…)"
            .into(),
    )
}

/// A conversation with the system's portal.
struct Portal {
    bus: Connection,
    /// Answers come as signals, whatever the question.
    answers: MessageStream,
    asked: u32,
}

impl Portal {
    async fn open() -> zbus::Result<Self> {
        let bus = Connection::session().await?;
        let answers = signals(&bus, "org.freedesktop.portal.Request", "Response", None).await?;
        Ok(Self {
            bus,
            answers,
            asked: 0,
        })
    }

    async fn call<B>(&self, method: &str, body: &B) -> zbus::Result<Message>
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        let bus = &self.bus;
        bus.call_method(Some(PORTAL), PORTAL_PATH, Some(SCREENCAST), method, body)
            .await
    }

    /// A name for an object of ours.
    fn token(&mut self) -> String {
        self.asked += 1;
        format!("ova{}_{}", std::process::id(), self.asked)
    }

    /// The answer to the question that was just put. `None` if the user does not want
    /// to.
    async fn answer(&mut self, question: &Message) -> zbus::Result<Option<Answer>> {
        let question: OwnedObjectPath = question.body().deserialize()?;
        loop {
            let next = poll_fn(|cx| Pin::new(&mut self.answers).poll_next(cx)).await;
            let answer = next.ok_or(zbus::Error::InvalidReply)??;
            if answer.header().path().is_some_and(|p| *p == *question) {
                let (code, results): (u32, Answer) = answer.body().deserialize()?;
                return Ok((code == 0).then_some(results));
            }
        }
    }

    /// A number the portal tells about itself.
    async fn property(&self, name: &str) -> Option<u32> {
        let properties = Some("org.freedesktop.DBus.Properties");
        let about = (SCREENCAST, name);
        let bus = &self.bus;
        let answer = bus.call_method(Some(PORTAL), PORTAL_PATH, properties, "Get", &about);
        let answer = answer.await.ok()?;
        let value: OwnedVariant = answer.body().deserialize().ok()?;
        value.try_into().ok()
    }
}

async fn signals(
    bus: &Connection,
    interface: &str,
    name: &str,
    path: Option<&str>,
) -> zbus::Result<MessageStream> {
    let mut rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(PORTAL)
        .interface(interface)
        .member(name);
    if let Some(path) = path {
        rule = rule.path(path);
    }
    MessageStream::for_match_rule(rule.build()?, bus, None).await
}

/// Ask the system for something to film. Takes as long as the user needs.
async fn ask() -> Result<Granted, MediaError> {
    let prepare = tokio::time::timeout(PROMPT, prepare());
    let late = || MediaError::Device("votre bureau ne répond pas à la demande de partage".into());
    let prepared = prepare.await.map_err(|_| late())?;
    let (mut portal, session) = prepared.map_err(|e| unavailable(&e))?;

    let failed = |e: zbus::Error| {
        MediaError::Device(format!("votre bureau a refusé le partage de l'écran ({e})"))
    };
    let token = portal.token();
    let options = Options::from([("handle_token", token.as_str().into())]);
    let question = portal.call("Start", &(&session, "", options)).await;
    let answer = portal.answer(&question.map_err(failed)?).await;
    let Some(answer) = answer.map_err(failed)? else {
        return Err(MediaError::Device(
            "vous n'avez rien choisi à montrer".into(),
        ));
    };
    let node = first_node(&answer)
        .ok_or_else(|| MediaError::Device("votre bureau n'a rien donné à montrer".into()))?;

    let path = Some(session.as_str());
    let closed = signals(
        &portal.bus,
        "org.freedesktop.portal.Session",
        "Closed",
        path,
    )
    .await;
    let options = Options::new();
    let remote = portal
        .call("OpenPipeWireRemote", &(&session, options))
        .await;
    let remote = remote.map_err(failed)?;
    let pipewire: zbus::OwnedFd = remote.body().deserialize().map_err(failed)?;
    Ok(Granted {
        node,
        pipewire: pipewire.into(),
        permission: Permission {
            closed: closed.map_err(failed)?,
            _bus: portal.bus,
        },
    })
}

/// Everything before the user is asked.
async fn prepare() -> zbus::Result<(Portal, OwnedObjectPath)> {
    let mut portal = Portal::open().await?;
    let refused = || zbus::Error::Failure("refusé".into());

    let (token, name) = (portal.token(), portal.token());
    let options = Options::from([
        ("handle_token", token.as_str().into()),
        ("session_handle_token", name.as_str().into()),
    ]);
    let question = portal.call("CreateSession", &(options,)).await?;
    let mut answer = portal.answer(&question).await?.ok_or_else(refused)?;
    let session = answer.remove("session_handle").ok_or_else(refused)?;
    // A character string rather than a path: an old mistake that stayed.
    let session = String::try_from(session)?;
    let session = OwnedObjectPath::try_from(session)?;

    let token = portal.token();
    let mut options = Options::from([("handle_token", token.as_str().into())]);
    // Monitors and windows, of what there is.
    let kinds = portal.property("AvailableSourceTypes").await.unwrap_or(1);
    options.insert("types", (kinds & 3).max(1).into());
    // With the pointer drawn in the pictures, if possible.
    let pointers = portal.property("AvailableCursorModes").await.unwrap_or(0);
    if pointers & 2 != 0 {
        options.insert("cursor_mode", 2u32.into());
    }
    let question = portal.call("SelectSources", &(&session, options)).await?;
    portal.answer(&question).await?.ok_or_else(refused)?;
    Ok((portal, session))
}

/// Where the pictures come out: the first of `streams`, `a(ua{sv})`.
fn first_node(answer: &Answer) -> Option<u32> {
    let streams: Variant<'_> = answer.get("streams")?.try_clone().ok()?.into();
    let Variant::Array(streams) = streams else {
        return None;
    };
    let Variant::Structure(first) = streams.inner().first()? else {
        return None;
    };
    match first.fields().first()? {
        Variant::U32(node) => Some(*node),
        _ => None,
    }
}

/// The pictures of a screen, one after the other.
struct Pictures {
    inbox: Rc<Inbox>,
    /// When the last one was passed on.
    given: Option<Instant>,
    _listener: StreamListener<Rc<Inbox>>,
    _stream: StreamRc,
    main: MainLoopRc,
}

/// What comes from PipeWire, until it is looked at.
#[derive(Default)]
struct Inbox {
    /// How the pictures to come are made.
    format: Cell<Option<(Layout, Rectangle)>>,
    latest: RefCell<Option<Copied>>,
    /// Where to copy the next one.
    spare: RefCell<Vec<u8>>,
    /// Whether pictures ever came.
    began: Cell<bool>,
    /// Since when they stopped.
    paused: Cell<Option<Instant>>,
    ended: RefCell<Option<String>>,
}

/// A picture of our own.
struct Copied {
    layout: Layout,
    width: u32,
    height: u32,
    stride: usize,
    data: Vec<u8>,
}

impl Pictures {
    fn start(remote: OwnedFd, node: u32) -> Result<Self, pipewire::Error> {
        pipewire::init();
        let main = MainLoopRc::new(None)?;
        let core = ContextRc::new(&main, None)?.connect_fd_rc(remote, None)?;
        let about = properties! {
            "media.type" => "Video",
            "media.category" => "Capture",
            "media.role" => "Screen",
        };
        let stream = StreamRc::new(core, "ova", about)?;
        let inbox = Rc::new(Inbox::default());
        let listener = stream
            .add_local_listener_with_user_data(inbox.clone())
            .state_changed(|_, inbox, _, now| match now {
                StreamState::Error(why) => inbox.end(why),
                StreamState::Unconnected if inbox.began.get() => inbox.end(String::new()),
                StreamState::Paused if inbox.began.get() => {
                    inbox.paused.set(Some(Instant::now()));
                }
                StreamState::Streaming => {
                    inbox.began.set(true);
                    inbox.paused.set(None);
                }
                _ => {}
            })
            .param_changed(|stream, inbox, kind, value| {
                if kind != ParamType::Format.as_raw() {
                    return;
                }
                inbox.format.set(value.and_then(format));
                if inbox.format.get().is_some() {
                    let wants = [memory_wanted(), crop_wanted()];
                    let wants = wants.each_ref().map(PodBuf::new);
                    let mut wants: Vec<&Pod> =
                        wants.iter().filter_map(|w| w.as_deref().ok()).collect();
                    if let Err(e) = stream.update_params(&mut wants) {
                        inbox.end(e.to_string());
                    }
                }
            })
            .process(|stream, inbox| {
                // Only the latest is of interest.
                let mut latest = None;
                while let Some(buffer) = stream.dequeue_buffer() {
                    latest = Some(buffer);
                }
                if let Some(picture) = latest.and_then(|b| inbox.copy(&b)) {
                    if let Some(old) = inbox.latest.replace(Some(picture)) {
                        inbox.spare.replace(old.data);
                    }
                }
            })
            .register()?;
        let formats =
            PodBuf::new(&formats_wanted()).map_err(|_| pipewire::Error::CreationFailed)?;
        // What the user chose, and nothing else once it is gone.
        let flags = StreamFlags::AUTOCONNECT | StreamFlags::DONT_RECONNECT;
        stream.connect(Direction::Input, Some(node), flags, &mut [&formats])?;
        Ok(Self {
            inbox,
            given: None,
            _listener: listener,
            _stream: stream,
            main,
        })
    }

    /// The latest one, at most one each `period`. One that comes too early waits for
    /// its turn, unless another replaces it: the last change is always seen.
    fn next(
        &mut self,
        patience: Duration,
        period: Duration,
        seen: &mut dyn FnMut(&Raw<'_>),
    ) -> Result<bool, MediaError> {
        let failed = |why: &str| {
            tracing::info!("PipeWire : {why}");
            MediaError::Device("ce que vous montriez n'est plus là".into())
        };
        let until = Instant::now() + patience;
        let turn = self.given.map(|g| g + period);
        let mut wait = Duration::ZERO;
        loop {
            let done = self.main.loop_().iterate(Timeout::Finite(wait));
            done.map_err(|e| failed(&e.to_string()))?;
            if let Some(why) = self.inbox.ended.borrow_mut().take() {
                return Err(failed(&why));
            }
            let now = Instant::now();
            if self.inbox.paused.get().is_some_and(|p| now - p > PAUSE) {
                return Err(failed("plus aucune image"));
            }
            let early = turn.filter(|t| *t > now);
            if early.is_none() {
                if let Some(picture) = self.inbox.latest.take() {
                    self.given = Some(now);
                    seen(&picture.raw());
                    self.inbox.spare.replace(picture.data);
                    return Ok(true);
                }
            }
            if now >= until {
                return Ok(false);
            }
            let held = early.filter(|_| self.inbox.latest.borrow().is_some());
            let next = held.map_or(until, |t| t.min(until));
            wait = (next - now).max(Duration::from_millis(1));
        }
    }
}

impl Copied {
    fn raw(&self) -> Raw<'_> {
        Raw {
            layout: self.layout,
            width: self.width,
            height: self.height,
            stride: self.stride,
            data: &self.data,
        }
    }
}

impl Inbox {
    fn end(&self, why: String) {
        self.ended.replace(Some(why));
    }

    /// The picture in this buffer, if there is one.
    fn copy(&self, buffer: &Buffer<'_>) -> Option<Copied> {
        let (layout, size) = self.format.get()?;
        let plane = buffer.datas().first()?;
        let chunk = plane.chunk()?;
        // Some say this way that nothing changed.
        if chunk.size() == 0 || chunk.flags().contains(ChunkFlags::CORRUPTED) {
            return None;
        }
        let stride = usize::try_from(chunk.stride()).ok()?;
        // Windows are given in a larger picture.
        let part = buffer.crop().map(|r| Part {
            x: usize::try_from(r.position.x).unwrap_or(0),
            y: usize::try_from(r.position.y).unwrap_or(0),
            width: r.size.width,
            height: r.size.height,
        });
        let part = part.unwrap_or(Part {
            x: 0,
            y: 0,
            width: size.width,
            height: size.height,
        });
        let bytes = part.within(chunk.offset() as usize, stride, layout, size)?;
        if bytes.end > plane.max_size() as usize {
            return None;
        }
        let mut data = self.spare.take();
        data.clear();
        if plane.type_() == DataType::MemFd {
            // Read rather than mapped: whatever the other side does to this memory
            // meanwhile, the worst is a strange picture.
            data.resize(bytes.len(), 0);
            let memory = File::from(plane.fd()?.try_clone_to_owned().ok()?);
            let start = u64::from(plane.map_offset()) + bytes.start as u64;
            memory.read_exact_at(&mut data, start).ok()?;
        } else {
            data.extend_from_slice(plane.data()?.get(bytes)?);
        }
        Some(Copied {
            layout,
            width: part.width,
            height: part.height,
            stride,
            data,
        })
    }
}

/// Part of a picture.
#[derive(Debug, Clone, Copy)]
struct Part {
    x: usize,
    y: usize,
    width: u32,
    height: u32,
}

impl Part {
    /// Where its bytes are, from the first pixel to the last, if it is really in the
    /// picture.
    fn within(
        &self,
        offset: usize,
        stride: usize,
        layout: Layout,
        size: Rectangle,
    ) -> Option<Range<usize>> {
        let pixel = match layout {
            Layout::Rgb | Layout::Bgr => 3,
            _ => 4,
        };
        let (w, h) = (self.width as usize, self.height as usize);
        let fits = w > 0
            && h > 0
            && self.x.checked_add(w)? <= size.width as usize
            && self.y.checked_add(h)? <= size.height as usize
            && stride >= size.width as usize * pixel;
        let start = offset
            .checked_add(self.y.checked_mul(stride)?)?
            .checked_add(self.x * pixel)?;
        let length = stride.checked_mul(h - usize::from(h > 0))? + w * pixel;
        fits.then_some(start..start.checked_add(length)?)
    }
}

/// The ways of writing pixels that are understood, the best first.
const FORMATS: [(VideoFormat, Layout); 6] = [
    (VideoFormat::BGRx, Layout::Bgrx),
    (VideoFormat::RGBx, Layout::Rgbx),
    (VideoFormat::BGRA, Layout::Bgrx),
    (VideoFormat::RGBA, Layout::Rgbx),
    (VideoFormat::RGB, Layout::Rgb),
    (VideoFormat::BGR, Layout::Bgr),
];

fn format(value: &Pod) -> Option<(Layout, Rectangle)> {
    let mut info = VideoInfoRaw::new();
    info.parse(value).ok()?;
    let layout = FORMATS.iter().find(|(f, _)| *f == info.format())?.1;
    Some((layout, info.size()))
}

fn formats_wanted() -> Value {
    let size = |width, height| Rectangle { width, height };
    let rate = |num, denom| Fraction { num, denom };
    let [(a, _), (b, _), (c, _), (d, _), (e, _), (f, _)] = FORMATS;
    Value::Object(object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        property!(FormatProperties::MediaType, Id, MediaType::Video),
        property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            a,
            a,
            b,
            c,
            d,
            e,
            f
        ),
        property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            size(1920, 1080),
            size(1, 1),
            size(16384, 16384)
        ),
        // Whenever something changes…
        property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            rate(0, 1),
            rate(0, 1),
            rate(1000, 1)
        ),
        // …but no more often than needed.
        property!(
            FormatProperties::VideoMaxFramerate,
            Choice,
            Range,
            Fraction,
            rate(MOST_RATE, 1),
            rate(1, 1),
            rate(MOST_RATE, 1)
        ),
    ))
}

/// Pictures in ordinary memory: those of graphics cards cannot be read by everyone.
fn memory_wanted() -> Value {
    let kinds = [DataType::MemPtr, DataType::MemFd];
    let kinds = kinds.iter().fold(0, |all, k| all | 1 << k.as_raw());
    Value::Object(object!(
        SpaTypes::ObjectParamBuffers,
        ParamType::Buffers,
        property!(ParamBuffers::DataType, Choice, Flags, Int, kinds, kinds),
    ))
}

fn crop_wanted() -> Value {
    let size = size_of::<MetaVideoCrop>() as i32;
    Value::Object(object!(
        SpaTypes::ObjectParamMeta,
        ParamType::Meta,
        property!(ParamMeta::Type, Id, MetaType::VideoCrop),
        property!(ParamMeta::Size, Int, size),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_stay_inside_their_picture() {
        // 4 × 3 pixels of 4 bytes, with 2 bytes more at the end of rows, after 5 others.
        let size = Rectangle {
            width: 4,
            height: 3,
        };
        let take = |x, y, width, height, stride| {
            let part = Part {
                x,
                y,
                width,
                height,
            };
            part.within(5, stride, Layout::Bgrx, size)
        };
        assert_eq!(take(0, 0, 4, 3, 18), Some(5..5 + 18 * 2 + 16));
        assert_eq!(take(1, 1, 2, 2, 18), Some(5 + 18 + 4..5 + 18 + 4 + 18 + 8));
        for (x, y, w, h) in [(0, 0, 5, 3), (0, 0, 4, 4), (3, 0, 2, 1), (0, 3, 1, 1)] {
            assert_eq!(take(x, y, w, h, 18), None);
        }
        assert_eq!(take(0, 0, 0, 0, 18), None);
        assert_eq!(take(0, 0, 4, 3, 15), None, "rows do not overlap");
        assert_eq!(take(usize::MAX, usize::MAX, 1, 1, 18), None);
        assert_eq!(take(0, 0, 4, 3, usize::MAX), None);
    }

    #[test]
    fn what_is_asked_of_pipewire_is_well_formed() {
        for value in [formats_wanted(), memory_wanted(), crop_wanted()] {
            let pod = PodBuf::new(&value).unwrap();
            let read = pipewire::spa::pod::deserialize::PodDeserializer::deserialize_any_from(
                pod.as_bytes(),
            );
            assert_eq!(read.unwrap().1, value);
        }
    }
}
