//! The application: what the user sees and does.
//!
//! [`App`] takes in what happens — keys, news from the server, finished tasks —
//! one thing at a time, and draws itself on a surface when asked. It touches the
//! terminal only through the [`Effect`]s it leaves behind, so that tests can use
//! it like someone would, keys in and screen out, without any terminal.
//!
//! Requests to the server go through [`App::ask`], with what to do of the answer
//! right beside; everything received goes through [`App::take_in`] first, which
//! keeps the [`Model`] up to date.

mod call;
mod chat;
mod command;
mod compose;
mod dialog;
mod emoji;
mod files;
mod forms;
mod lists;
mod memory;
mod net;
mod pictures;
mod player;
mod screen;
mod share;
mod side;
mod sound;
mod stage;
mod update;
mod viewer;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ova_media::sight::Sight;
use ova_media::sound::{Devices, Sound};
use ova_media::Device;
use ova_net::{Fingerprint, ServerAddr};
use ova_proto::{
    Attachment, ClientMsg, ErrorCode, MessageId, MessageTarget, Permissions, ReadState,
    RemovalReason, Secret, ServerId, ServerMsg, VideoSource,
};
use ova_term::{Event, ImageTier, Key, KeyCode, Modifiers, Pixels, RgbImage, Size};
use ova_ui::Theme;
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinHandle;

use crate::config::{self, Config, Notifications, Paths, State};
use crate::keymap::{key_name, parse_key, Action, Keymap};
use crate::live::{FilmOf, LiveEvent, Ringer};
use crate::model::{Alert, Consequence, Model};
use crate::remote::{free_path, NetEvent, RequestId, TransferError};
use crate::when;

use call::{Call, Ringing};
use chat::{ChatView, Look};
use command::{BrowseKind, Command, FormKind, Question};
use compose::{Composer, Mode, Person, Staged, StagedState, MAX_FILES};
use dialog::{Dialog, Layer, Page};
use memory::Memory;
pub use net::explain;
use net::Link;
use pictures::{Pictures, Preview, Shown};
use side::{Members, Sidebar};
use sound::Trial;
use stage::Stage;
pub use update::Renewal;
use update::{Update, Why};

/// Messages asked for at a time.
const PAGE: u16 = 50;

/// How long a word from the program stays on the screen.
const TOAST: Duration = Duration::from_secs(5);

/// How often others are told that the user is still typing.
const TYPING_EVERY: Duration = Duration::from_secs(3);

/// Something that happened elsewhere than on the keyboard.
#[derive(Debug)]
pub enum AppEvent {
    /// News from the server of this generation.
    Net(u64, NetEvent),
    /// A server said who it is, or not.
    Probed(u64, ServerAddr, Result<Fingerprint, String>),
    /// A folder was read.
    Listed(u64, Result<Vec<files::Found>, String>),
    /// This much of a file was sent.
    Uploading(MessageTarget, u64, u64),
    /// A file was sent, or not.
    Uploaded(MessageTarget, u64, Result<Attachment, String>),
    /// The preview of this content is ready, or never will be.
    Previewed(String, Result<Shown, String>),
    /// Something about a file being looked at.
    Viewer(u64, viewer::ViewerEvent),
    /// This much of the files being saved was received.
    Saving(u64, String),
    /// Files were saved, or not.
    Saved(u64, Result<PathBuf, String>),
    /// The microphones and speakers there are.
    Devices(u64, Result<Devices, String>),
    /// Something happened in this call.
    Live(u64, LiveEvent),
    /// The cameras or screens there are.
    Sights(u64, Result<Vec<Device>, String>),
    /// A film has a new picture to show.
    Picture,
    /// This camera or screen cannot be filmed, or not any more.
    FilmLost(u64, String),
    /// Something about new versions of Ova.
    Update(update::UpdateEvent),
    /// What Ova remembers could not be written.
    Forgotten(String),
}

/// Something to be done outside, by whoever runs the application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Put this in the clipboard.
    Copy(String),
    /// Ring the terminal's bell.
    Bell,
    /// Have the desktop show this title and text.
    Notify(String, String),
    /// Call the window this.
    Title(String),
    /// Show pictures this way, or the best way.
    Images(Option<ImageTier>),
    /// Open this link in the browser.
    Open(String),
    /// Quit.
    Quit,
    /// Quit, and begin again with this program.
    Restart(PathBuf),
}

/// Where the keyboard is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    /// The conversations column.
    Sidebar,
    /// The messages.
    Chat,
    /// The message being written.
    Composer,
    /// The people column.
    Members,
}

/// Why the server did not do something.
#[derive(Clone, Debug)]
struct Refusal {
    code: Option<ErrorCode>,
    text: String,
    /// It is the connection that failed.
    lost: bool,
}

impl Refusal {
    fn saying(text: String) -> Self {
        Self {
            code: None,
            text,
            lost: false,
        }
    }

    fn lost() -> Self {
        Self {
            code: None,
            text: "pas de connexion au serveur".into(),
            lost: true,
        }
    }
}

type Answer = Result<ServerMsg, Refusal>;
type Then = Box<dyn FnOnce(&mut App, Answer)>;
type Later = Box<dyn FnOnce(&mut App)>;

/// A word from the program.
#[derive(Debug, Clone)]
struct Toast {
    id: u64,
    text: String,
    /// The conversation it is about, if any: opening it is having read it.
    about: Option<MessageTarget>,
    bad: bool,
    until: Instant,
}

/// What the application starts from.
#[derive(Debug)]
pub struct Setup {
    /// Where its files are.
    pub paths: Paths,
    /// The user's preferences.
    pub config: Config,
    /// What it remembers.
    pub state: State,
    /// Microphones and speakers.
    pub sound: Arc<dyn Sound>,
    /// Cameras and screens.
    pub sight: Arc<dyn Sight>,
    /// Where new versions come from, if this program may be replaced.
    pub renewal: Option<Renewal>,
    /// Where tasks report. Whoever runs the application gives what comes there
    /// to [`App::on_event`].
    pub events: mpsc::Sender<AppEvent>,
}

/// The application.
pub struct App {
    paths: Paths,
    config: Config,
    state: State,
    keymap: Keymap,
    theme: Theme,
    events: mpsc::Sender<AppEvent>,
    effects: Vec<Effect>,

    // The server.
    link: Option<Link>,
    generation: u64,
    probing: Option<(u64, String)>,
    pending: HashMap<RequestId, Then>,
    model: Model,
    signed_in: bool,
    /// Logged in, the state is on its way.
    syncing: bool,
    /// What was typed to log in, until it is accepted.
    credentials: Option<(String, Secret)>,
    reloading: HashSet<ServerId>,
    reload_again: HashSet<ServerId>,
    loading_older: Option<MessageTarget>,
    /// A message looked for in what was said before, and how far back so far.
    seeking: Option<(MessageTarget, MessageId, u32)>,
    /// Messages that never left for want of a connection.
    unsent: HashSet<u64>,

    // The screen.
    size: Size,
    window_focused: bool,
    /// When the keyboard was last used.
    touched: Option<Instant>,
    focus: Focus,
    current: Option<MessageTarget>,
    views: HashMap<MessageTarget, ChatView>,
    composers: HashMap<MessageTarget, Composer>,
    sidebar: Sidebar,
    members: Members,
    show_sidebar: bool,
    show_members: bool,
    layers: Vec<Layer>,
    last_layer: u64,
    /// All dialogs were closed while one was handling a key.
    closed_all: bool,
    /// To be done once a dialog has handled its key.
    after_key: Vec<Later>,
    toasts: Vec<Toast>,
    title: String,
    /// The way pictures and videos show.
    terminal: TerminalLook,
    pictures: Pictures,

    // Calls.
    sound: Arc<dyn Sound>,
    sight: Arc<dyn Sight>,
    call: Option<Call>,
    /// The last request to join a call, still unanswered.
    joining: Option<(u64, MessageTarget)>,
    ringing: Option<Ringing>,
    ringer: Option<Ringer>,
    /// Whether the call is shown in place of the messages.
    show_call: bool,
    stage: Stage,
    /// The films on the screen, as last drawn.
    films_wanted: BTreeSet<FilmOf>,
    film_pace: FilmPace,
    /// The user is listening to themselves.
    trial: Option<Trial>,
    /// The last request for the list of devices.
    listing_devices: u64,

    // Tasks.
    last_request: u64,
    last_folder: Option<PathBuf>,
    fetching: Arc<Semaphore>,
    notified: HashMap<MessageTarget, Instant>,
    next_stats: Instant,
    memory: Memory,
    state_changed: bool,
    update: Update,
}

/// What the terminal can show.
#[derive(Debug, Clone, Default)]
struct TerminalLook {
    pixels: Option<Pixels>,
    video: bool,
}

/// How films should go for the terminal to keep up.
#[derive(Clone, Copy, Debug, Default)]
pub struct FilmPace {
    /// No new picture for now: the rest has its turn.
    pub held: bool,
    /// How many pixels all pictures may have together, if it matters.
    pub pixels: Option<u32>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("signed_in", &self.signed_in)
            .field("current", &self.current)
            .field("focus", &self.focus)
            .field("layers", &self.layers.len())
            .finish_non_exhaustive()
    }
}

/// Lets a word of progress through from time to time only.
struct Pace {
    begun: Instant,
    /// When the last one went, in milliseconds since then.
    last: AtomicU64,
}

impl Pace {
    fn new() -> Self {
        Self {
            begun: Instant::now(),
            last: AtomicU64::new(0),
        }
    }

    fn due(&self) -> bool {
        let now = when::whole_ms(self.begun.elapsed());
        let due = now >= self.last.load(Ordering::Relaxed) + 100;
        if due {
            self.last.store(now, Ordering::Relaxed);
        }
        due
    }
}

/// With a capital, to stand on its own.
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().into_iter().flat_map(char::to_uppercase);
    first.chain(chars).collect()
}

/// A number of things, as French counts them: none is singular.
fn many(n: usize, one: &str, several: &str) -> String {
    format!("{n} {}", if n > 1 { several } else { one })
}

/// What a problem with a file means.
fn plain_io(e: &std::io::Error) -> String {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::NotFound => "introuvable".into(),
        ErrorKind::PermissionDenied => "accès refusé".into(),
        ErrorKind::StorageFull => "il n'y a plus de place sur le disque".into(),
        ErrorKind::TimedOut => "pas de réponse".into(),
        _ => e.to_string(),
    }
}

fn explain_transfer(e: &TransferError) -> String {
    match e {
        TransferError::Local(e) => plain_io(e),
        other => other.to_string(),
    }
}

/// A QR code, one pixel per module, light border included.
fn qr(text: &str) -> Option<Arc<RgbImage>> {
    const BORDER: usize = 2;
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::L).ok()?;
    let (width, colors) = (code.width(), code.to_colors());
    let side = (width + 2 * BORDER) as u32;
    let image = RgbImage::from_fn(side, side, |x, y| {
        let inside = |v: u32| (v as usize).checked_sub(BORDER).filter(|v| *v < width);
        let dark = inside(x)
            .zip(inside(y))
            .is_some_and(|(x, y)| colors[y * width + x] == qrcode::Color::Dark);
        ova_term::Rgb::from_u32(if dark { 0x00_00_00 } else { 0xff_ff_ff })
    });
    Some(Arc::new(image))
}

/// Decode a picture to be shown.
async fn decode(
    path: PathBuf,
    fit: (u32, u32),
    background: ova_term::Rgb,
    pixels: Pixels,
) -> Result<Shown, String> {
    let picture = viewer::decode_picture(path, fit, background).await?;
    Shown::new(picture, pixels).ok_or_else(|| "image illisible".into())
}

impl App {
    /// Ready to start.
    #[must_use]
    pub fn new(setup: Setup) -> Self {
        let keymap = setup.config.keymap().unwrap_or_default();
        let theme = setup.config.palette();
        let update = Update::new(setup.renewal);
        let mut app = Self {
            memory: Memory::at(setup.paths.state.clone()),
            paths: setup.paths,
            state: setup.state,
            update,
            keymap,
            theme,
            events: setup.events,
            effects: Vec::new(),
            link: None,
            generation: 0,
            probing: None,
            pending: HashMap::new(),
            model: Model::default(),
            signed_in: false,
            syncing: false,
            credentials: None,
            reloading: HashSet::new(),
            reload_again: HashSet::new(),
            loading_older: None,
            seeking: None,
            unsent: HashSet::new(),
            size: Size::new(80, 24),
            window_focused: true,
            touched: None,
            focus: Focus::Composer,
            current: None,
            views: HashMap::new(),
            composers: HashMap::new(),
            sidebar: Sidebar::default(),
            members: Members::default(),
            show_sidebar: true,
            show_members: true,
            layers: Vec::new(),
            last_layer: 0,
            closed_all: false,
            after_key: Vec::new(),
            toasts: Vec::new(),
            title: String::new(),
            terminal: TerminalLook::default(),
            pictures: Pictures::default(),
            sound: setup.sound,
            sight: setup.sight,
            call: None,
            joining: None,
            ringing: None,
            ringer: None,
            show_call: false,
            stage: Stage::default(),
            films_wanted: BTreeSet::new(),
            film_pace: FilmPace::default(),
            trial: None,
            listing_devices: 0,
            last_request: 0,
            last_folder: None,
            // The server accepts four at once; one stays free for what the user
            // asks for.
            fetching: Arc::new(Semaphore::new(3)),
            notified: HashMap::new(),
            next_stats: Instant::now(),
            state_changed: false,
            config: setup.config,
        };
        if let Some(tier) = app.config.image_tier() {
            app.effects.push(Effect::Images(Some(tier)));
        }
        let received = app.paths.cache.join("images");
        std::thread::spawn(move || pictures::trim(&received));
        app
    }

    /// What the terminal can show, once known and each time it changes.
    pub fn set_terminal(&mut self, pixels: Pixels, video: bool) {
        let first = self.terminal.pixels.is_none();
        let changed = self.terminal.pixels != Some(pixels);
        self.terminal = TerminalLook {
            pixels: Some(pixels),
            video,
        };
        self.pictures.pixels = (pixels.tier.can_image() && self.config.previews).then_some(pixels);
        if changed {
            self.pictures.clear();
        }
        if first && !pixels.tier.can_image() {
            self.toast(
                "Ce terminal n'affiche pas les images : vous pourrez les enregistrer.",
                false,
                Duration::from_secs(12),
            );
        }
    }

    /// How films should go, from now on.
    pub fn pace_films(&mut self, pace: FilmPace) {
        self.film_pace = pace;
    }

    /// What is to be done outside since last asked.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// What is known of the server, as it was last heard.
    #[must_use]
    pub fn known(&self) -> &Model {
        &self.model
    }

    /// Whether answers are still awaited from the server.
    #[must_use]
    pub fn is_waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Say goodbye to the server and remember what must be.
    pub async fn finish(&mut self) {
        // The microphone first, then whatever is heard.
        self.call = None;
        self.trial = None;
        self.ringer = None;
        self.layers.clear();
        let written = self.write_state();
        if let Some(link) = self.link.take() {
            link.remote.close().await;
        }
        let _ = written.await;
    }

    // --- What happens ----------------------------------------------------

    /// Something came from the terminal.
    pub fn on_input(&mut self, event: Event) {
        if matches!(event, Event::Key(_) | Event::Paste(_)) {
            self.touched = Some(Instant::now());
        }
        match event {
            Event::Key(key) => self.on_key(key),
            Event::Paste(text) => self.on_paste(&text),
            Event::Resize(size) => self.size = size,
            Event::FocusGained => self.window_focused = true,
            Event::FocusLost => self.window_focused = false,
            _ => {}
        }
        self.settle_down();
    }

    /// Something happened elsewhere.
    pub fn on_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::Net(generation, event) => self.on_net(generation, event),
            AppEvent::Probed(request, address, answer) => self.probed(request, address, answer),
            AppEvent::Listed(request, found) => self.listed(request, found),
            AppEvent::Uploading(target, key, sent) => {
                if let Some(f) = self.staged(target, key) {
                    f.state = StagedState::Sending(sent);
                }
            }
            AppEvent::Uploaded(target, key, result) => self.uploaded(target, key, result),
            AppEvent::Previewed(hash, shown) => {
                let preview = match shown {
                    Ok(shown) => Preview::Ready(shown),
                    Err(why) => Preview::Failed(why),
                };
                self.pictures.put(&hash, preview);
            }
            AppEvent::Viewer(request, event) => self.viewer_event(request, event),
            AppEvent::Saving(id, text) => self.progress(id, text),
            AppEvent::Saved(id, result) => {
                self.toasts.retain(|t| t.id != id);
                match result {
                    Ok(path) => {
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        let folder = path.parent().map(config::short_path).unwrap_or_default();
                        self.say(format!("{name} enregistré dans {folder}"));
                    }
                    Err(why) => self.complain(format!("Enregistrement impossible : {why}")),
                }
            }
            AppEvent::Devices(request, found) => self.devices_listed(request, found),
            AppEvent::Live(id, event) => self.on_live(id, event),
            AppEvent::Sights(request, found) => self.sights_listed(request, found),
            AppEvent::Picture => {} // whoever draws takes the latest one
            AppEvent::FilmLost(id, why) => self.film_lost(id, &why),
            AppEvent::Update(event) => self.on_update(event),
            AppEvent::Forgotten(why) => {
                self.complain(format!("Impossible de retenir vos réglages : {why}"));
            }
        }
        self.settle_down();
    }

    /// Time passed.
    pub fn on_tick(&mut self) {
        let now = Instant::now();
        self.toasts.retain(|t| t.until > now);
        self.tick_ringing();
        if now >= self.next_stats {
            self.next_stats = now + Duration::from_secs(2);
            if let Some(link) = &mut self.link {
                link.stats = link.remote.stats();
            }
            if std::mem::take(&mut self.state_changed) {
                self.write_state();
            }
            self.tick_update();
        }
        self.settle_down();
    }

    /// When [`App::on_tick`] should be called at the latest.
    #[must_use]
    pub fn next_tick(&self) -> Duration {
        let now = Instant::now();
        let second = Duration::from_secs(1);
        let moving = self.pictures.next_change();
        let toast = self.toasts.iter().map(|t| t.until).min();
        let viewed = self.layers.iter().filter_map(|l| match &l.dialog {
            Dialog::Viewer(viewer) => viewer.next_change(),
            _ => None,
        });
        let soonest = moving.into_iter().chain(toast).chain(viewed).min();
        soonest
            .map_or(second, |at| at.saturating_duration_since(now).min(second))
            .max(Duration::from_millis(15))
    }

    /// After anything: what follows from the new state.
    fn settle_down(&mut self) {
        self.update_reading();
        self.end_trial();
        self.follow_call();
        if self.ringing.is_none() {
            self.ringer = None;
        }
        let title = self.window_title();
        if title != self.title {
            self.effects.push(Effect::Title(title.clone()));
            self.title = title;
        }
    }

    fn window_title(&self) -> String {
        let personal = self
            .model
            .dms
            .iter()
            .map(|d| self.model.unread(MessageTarget::Dm(d.id)).0);
        let mentions = self
            .model
            .guilds
            .iter()
            .map(|g| self.model.unread_in_server(g.summary.id).1);
        let waiting: u32 = personal.chain(mentions).sum();
        let place = match self.current.filter(|_| self.signed_in) {
            Some(target) => format!("{} · Ova", self.model.title(target)),
            None => "Ova".into(),
        };
        if waiting > 0 {
            format!("({waiting}) {place}")
        } else {
            place
        }
    }

    /// Whether the user is looking at the latest messages: they are then read.
    fn update_reading(&mut self) {
        let looking = self.window_focused && self.signed_in && self.layers.is_empty();
        let reading = self.current.filter(|t| {
            looking && self.chat_in_sight() && self.views.get(t).is_some_and(ChatView::at_end)
        });
        self.model.reading = reading;
        self.model.reviewing = self
            .current
            .filter(|t| self.views.get(t).is_some_and(|v| !v.at_end()));
        let Some(target) = reading else { return };
        let chat = self.model.chats.get(&target);
        let last = chat.filter(|c| c.loaded).and_then(|c| c.messages.last());
        let last = last.map_or(0, |m| m.id);
        if self.model.unread(target).0 == 0 {
            return;
        }
        if last > self.model.last_read(target) {
            self.mark_read(target, last);
        } else if chat.is_some_and(|c| c.loaded && !c.stale) {
            self.model.nothing_left(target);
        }
    }

    // --- The server ------------------------------------------------------

    /// Ask the server for something; `then` deals with the answer.
    fn ask(&mut self, msg: ClientMsg, then: impl FnOnce(&mut App, Answer) + 'static) {
        let for_state = matches!(
            msg,
            ClientMsg::Sync | ClientMsg::OpenServer { .. } | ClientMsg::History { .. }
        );
        let sent = self.link.as_ref().and_then(|l| l.remote.send(msg));
        match sent {
            Some(id) => {
                if for_state {
                    self.model.expect(id);
                }
                self.pending.insert(id, Box::new(then));
            }
            None => then(self, Err(Refusal::lost())),
        }
    }

    /// Ask the server for something that is of no consequence if it fails.
    fn quiet(&mut self, msg: ClientMsg) {
        self.ask(msg, |_, answer| {
            if let Err(e) = answer {
                tracing::debug!("refusé : {}", e.text);
            }
        });
    }

    fn on_reply(&mut self, id: RequestId, msg: ServerMsg) {
        let Some(then) = self.pending.remove(&id) else {
            return; // it concerned another session
        };
        self.call_event(&msg);
        let consequences = self.model.apply_answer(id, msg.clone(), Instant::now());
        self.deal_with(consequences);
        let answer = match msg {
            ServerMsg::Error { code, detail } => Err(Refusal {
                code: Some(code),
                text: detail,
                lost: false,
            }),
            msg => Ok(msg),
        };
        then(self, answer);
    }

    /// The connection is lost, and all answers with it.
    fn fail_pending(&mut self) {
        self.model.expect_nothing();
        let mut pending: Vec<_> = self.pending.drain().collect();
        pending.sort_by_key(|(id, _)| *id);
        for (_, then) in pending {
            then(self, Err(Refusal::lost()));
        }
        self.reloading.clear();
        self.loading_older = None;
    }

    /// Take in something the server says.
    fn take_in(&mut self, msg: ServerMsg) {
        self.call_event(&msg);
        let consequences = self.model.apply(msg, Instant::now());
        self.deal_with(consequences);
    }

    fn deal_with(&mut self, consequences: Vec<Consequence>) {
        for consequence in consequences {
            match consequence {
                Consequence::Reload(server) => self.reload(server),
                Consequence::MarkRead(target, id) => self.mark_read(target, id),
                Consequence::Alert(alert) => self.alert(alert),
                Consequence::Gone(target) => self.gone(target),
            }
        }
    }

    /// Ask for a server's description, once at a time.
    fn reload(&mut self, server: ServerId) {
        if !self.reloading.insert(server) {
            self.reload_again.insert(server);
            return;
        }
        self.ask(ClientMsg::OpenServer { server }, move |app, _| {
            app.reloading.remove(&server);
            if app.reload_again.remove(&server) {
                app.reload(server);
            }
            app.refresh_lists();
        });
    }

    fn mark_read(&mut self, target: MessageTarget, up_to: MessageId) {
        // As if it were done: the server only confirms.
        let state = ReadState::read_to(target, up_to);
        self.model
            .apply(ServerMsg::ReadUpdated { state }, Instant::now());
        self.quiet(ClientMsg::MarkRead { target, up_to });
    }

    fn mark_all_read(&mut self, only: Option<MessageTarget>) {
        let channels = self.model.channel_servers.keys().copied();
        let all = channels
            .map(MessageTarget::Channel)
            .chain(self.model.dms.iter().map(|d| MessageTarget::Dm(d.id)));
        let unread: Vec<MessageTarget> = all
            .filter(|t| only.is_none_or(|o| o == *t) && self.model.unread(*t).0 > 0)
            .collect();
        let count = unread.len();
        for target in unread {
            // The latest message may not be known here: ask for it.
            let latest = ClientMsg::History {
                target,
                before: None,
                limit: 1,
            };
            self.ask(latest, move |app, answer| {
                if let Ok(ServerMsg::HistoryPage { messages, .. }) = answer {
                    if let Some(last) = messages.first() {
                        app.mark_read(target, last.id);
                    }
                }
            });
        }
        match count {
            0 => self.say("Tout est déjà lu"),
            _ if only.is_none() => self.say("Tout est marqué comme lu"),
            _ => {}
        }
    }

    fn alert(&mut self, alert: Alert) {
        match alert {
            Alert::Message(msg) => {
                let server = self.model.server_of(msg.target);
                let name = self.model.name_of(msg.author, server);
                let place = match msg.target {
                    MessageTarget::Dm(d) => match self.model.dm(d) {
                        Some(dm) if dm.is_group => format!("{name} ({})", self.model.dm_name(dm)),
                        _ => name,
                    },
                    MessageTarget::Channel(_) => {
                        format!("{name} (#{})", self.model.title(msg.target))
                    }
                };
                let text = chat::describe(&msg.body, &msg.attachments);
                if self.current != Some(msg.target) || !self.chat_in_sight() {
                    self.say(format!("{place} : {text}"));
                    if let Some(toast) = self.toasts.last_mut() {
                        toast.about = Some(msg.target);
                    }
                }
                // One notification is enough when messages follow each other.
                let now = Instant::now();
                let recent = self.notified.get(&msg.target);
                if recent.is_some_and(|t| now.duration_since(*t) < Duration::from_secs(4)) {
                    return;
                }
                self.notified.insert(msg.target, now);
                let body = if self.config.notification_text {
                    text
                } else {
                    "nouveau message".into()
                };
                self.notify(&place, &body);
            }
            Alert::Ringing(target, user) => self.ring(target, user),
            Alert::Removed(name, reason) => match reason {
                RemovalReason::Kicked => self.complain(format!("Vous avez été exclu·e de {name}")),
                RemovalReason::Banned => self.complain(format!("Vous avez été banni·e de {name}")),
                RemovalReason::Deleted => self.say(format!("Le serveur {name} a été supprimé")),
                RemovalReason::Left => {}
            },
        }
    }

    /// Call the user's attention, if they are elsewhere.
    fn notify(&mut self, title: &str, body: &str) {
        match self.config.notifications {
            Notifications::Aucune => {}
            Notifications::Cloche => self.effects.push(Effect::Bell),
            Notifications::Bureau => {
                if !self.window_focused {
                    let effect = Effect::Notify(title.into(), body.into());
                    self.effects.push(effect);
                }
                self.effects.push(Effect::Bell);
            }
        }
    }

    /// A conversation is no longer accessible.
    fn gone(&mut self, target: MessageTarget) {
        self.views.remove(&target);
        self.composers.remove(&target);
        if self.call.as_ref().is_some_and(|c| c.target == target) {
            self.hang_up_locally();
        }
        if self.current == Some(target) {
            self.current = None;
            match self.somewhere() {
                Some(other) => self.show(other),
                None => self.focus = Focus::Sidebar,
            }
        }
    }

    // --- Conversations ---------------------------------------------------

    /// Go to a conversation.
    fn open(&mut self, target: MessageTarget) {
        self.close_all();
        self.show(target);
        self.focus = Focus::Composer;
        self.sidebar.selected = None;
    }

    /// Show a conversation, without moving the keyboard.
    fn show(&mut self, target: MessageTarget) {
        if !self.model.knows(target) {
            return;
        }
        let new = self.model.unread(target).0 > 0;
        let last_read = new.then(|| self.model.last_read(target));
        self.current = Some(target);
        self.views.insert(target, ChatView::opened(last_read));
        self.toasts.retain(|t| t.about != Some(target));
        self.show_call =
            self.call.as_ref().is_some_and(|c| c.target == target) && self.is_filmed(target);
        if let Some(known) = self.state.servers.first_mut() {
            known.last = Some(target);
            self.state_changed = true;
        }
        self.load_history(target);
    }

    fn load_history(&mut self, target: MessageTarget) {
        let chat = self.model.chats.get(&target);
        if chat.is_some_and(|c| c.loaded && !c.stale) {
            return;
        }
        let msg = ClientMsg::History {
            target,
            before: None,
            limit: PAGE,
        };
        self.ask(msg, |app, answer| {
            if let Err(e) = answer.as_ref().map(|_| ()) {
                if !e.lost {
                    app.complain(e.text.clone());
                }
            }
        });
    }

    fn load_older(&mut self, target: MessageTarget) {
        if self.loading_older.is_some() || !self.online() {
            return;
        }
        let chat = self.model.chats.get(&target);
        let Some(first) = chat.filter(|c| c.more).and_then(|c| c.messages.first()) else {
            return;
        };
        self.loading_older = Some(target);
        let msg = ClientMsg::History {
            target,
            before: Some(first.id),
            limit: PAGE,
        };
        self.ask(msg, |app, answer| {
            app.loading_older = None;
            let Some((place, id, pages)) = app.seeking.take() else {
                return;
            };
            match answer {
                Ok(_) if app.current == Some(place) => app.seek(id, pages),
                Err(e) if !e.lost => app.complain(e.text),
                _ => {}
            }
        });
    }

    /// Show a message of the current conversation, going back as far as needed.
    fn seek(&mut self, id: MessageId, pages: u32) {
        self.seeking = None;
        let Some(target) = self.current else { return };
        if self.with_view(|v, l| v.jump(l, id)) == Some(true) {
            self.focus = Focus::Chat;
            return;
        }
        let chat = self.model.chats.get(&target);
        if !chat.is_some_and(|c| c.is_before(id)) {
            return self.say("Ce message a été supprimé");
        }
        if !self.online() {
            return self.complain("Hors ligne : ce message est plus ancien que ceux affichés.");
        }
        if pages == 3 {
            self.say("Ce message est loin : n'importe quelle touche arrête la recherche");
        }
        self.seeking = Some((target, id, pages + 1));
        self.load_older(target);
    }

    /// Everything one can go to, in the order of the column.
    fn conversations(&self) -> Vec<MessageTarget> {
        self.sidebar_rows()
            .into_iter()
            .filter_map(|r| match r {
                side::Row::Dm(d) => Some(MessageTarget::Dm(d)),
                side::Row::Channel(c) => Some(MessageTarget::Channel(c)),
                _ => None,
            })
            .collect()
    }

    fn neighbour(&mut self, by: isize) {
        let all = self.conversations();
        if all.is_empty() {
            return;
        }
        let at = all.iter().position(|t| Some(*t) == self.current);
        let next = match at {
            Some(at) => (at as isize + by).rem_euclid(all.len() as isize) as usize,
            None => 0,
        };
        self.open(all[next]);
    }

    fn next_unread(&mut self) {
        // Those of folded servers too.
        let mut all = self.conversations();
        let mut hidden: Vec<MessageTarget> = self
            .model
            .channel_servers
            .keys()
            .map(|c| MessageTarget::Channel(*c))
            .filter(|t| !all.contains(t))
            .collect();
        hidden.sort_unstable();
        all.extend(hidden);
        let at = all.iter().position(|t| Some(*t) == self.current);
        let from = at.map_or(0, |i| i + 1);
        let order = all[from..].iter().chain(&all[..from]);
        let unread = |t: &&MessageTarget| self.model.unread(**t);
        // Those who called the user by name first.
        let mentioned = order.clone().find(|t| unread(t).1 > 0);
        let next = mentioned.or_else(|| order.clone().find(|t| unread(t).0 > 0));
        match next.copied() {
            Some(target) => self.open(target),
            None => self.say("Rien de nouveau"),
        }
    }

    fn write_to(&mut self, user: u64) {
        let known = self.model.dms.iter().find(|d| {
            !d.is_group && d.participants.iter().any(|p| p.id == user) && user != self.model.my_id()
        });
        if let Some(dm) = known {
            return self.open(MessageTarget::Dm(dm.id));
        }
        self.ask(ClientMsg::OpenDm { user }, |app, answer| match answer {
            Ok(ServerMsg::DmOpened { dm }) => app.open(MessageTarget::Dm(dm.id)),
            Ok(_) => {}
            Err(e) => app.complain(e.text),
        });
    }

    /// A server was created or joined: go there once its channels are known.
    fn arrived(&mut self, server: ServerId) {
        self.close_all();
        self.ask(ClientMsg::OpenServer { server }, move |app, answer| {
            if answer.is_err() {
                return;
            }
            let first = app.model.details(server).and_then(|d| d.channels.first());
            match first.map(|c| c.id) {
                Some(channel) => app.open(MessageTarget::Channel(channel)),
                None => app.focus = Focus::Sidebar,
            }
        });
    }

    /// Do something with the current conversation's view.
    fn with_view<T>(&mut self, f: impl FnOnce(&mut ChatView, &Look<'_>) -> T) -> Option<T> {
        let target = self.current?;
        let look = Look {
            model: &self.model,
            theme: &self.theme,
            pictures: &self.pictures,
            target,
            now: when::now_ms(),
        };
        let view = self.views.entry(target).or_default();
        Some(f(view, &look))
    }

    // --- Writing ---------------------------------------------------------

    fn composer(&mut self) -> Option<&mut Composer> {
        let target = self.current?;
        Some(self.composers.entry(target).or_default())
    }

    fn staged(&mut self, target: MessageTarget, key: u64) -> Option<&mut Staged> {
        let composer = self.composers.get_mut(&target)?;
        composer.files.iter_mut().find(|f| f.key == key)
    }

    fn may_write(&self) -> bool {
        self.current
            .is_some_and(|t| self.may_in(t, Permissions::SEND_MESSAGES))
    }

    /// The people who can be mentioned here.
    fn mentionable(&self) -> Vec<Person> {
        let Some(target) = self.current else {
            return Vec::new();
        };
        let me = self.model.my_id();
        let server = self.model.server_of(target);
        let ids: Vec<u64> = match target {
            MessageTarget::Dm(d) => {
                let dm = self.model.dm(d);
                dm.map_or_else(Vec::new, |d| d.participants.iter().map(|p| p.id).collect())
            }
            MessageTarget::Channel(_) => {
                server.map_or_else(Vec::new, |s| self.model.ordered_members(s).to_vec())
            }
        };
        ids.into_iter()
            .filter(|id| *id != me)
            .filter_map(|id| {
                Some(Person {
                    handle: self.model.users.get(&id)?.handle.clone(),
                    name: self.model.name_of(id, server),
                })
            })
            .collect()
    }

    /// The text being written changed.
    fn composed(&mut self) {
        let Some(target) = self.current else { return };
        let naming = self
            .composers
            .get(&target)
            .is_some_and(Composer::names_someone);
        let people = if naming {
            self.mentionable()
        } else {
            Vec::new()
        };
        let composer = self.composers.entry(target).or_default();
        composer.suggest(&people);
        let now = Instant::now();
        let writing = !composer.editor.is_empty() && !matches!(composer.mode, Mode::Edit(_));
        let told = composer.announced;
        if writing && told.is_none_or(|t| now.duration_since(t) > TYPING_EVERY) {
            composer.announced = Some(now);
            self.quiet(ClientMsg::Typing { target });
        }
    }

    /// Send what was written.
    fn send(&mut self) {
        let Some(target) = self.current else { return };
        if !self.may_write() {
            return self.complain("Vous ne pouvez pas écrire ici.");
        }
        let composer = self.composers.entry(target).or_default();
        composer.completion = None;
        let text = composer.editor.text().trim().to_string();
        if let Mode::Edit(id) = composer.mode {
            return self.send_edit(target, id, &text);
        }
        if text.is_empty() && composer.files.is_empty() {
            return;
        }
        if composer.files_failed() {
            return self.complain("Un fichier n'a pas pu partir : Ctrl+X le retire.");
        }
        if !composer.files_ready() {
            composer.waiting = true;
            return self.say("Le message partira dès que les fichiers seront envoyés");
        }
        let (_, attachments, reply_to) = composer.take();
        let key = self.model.sending(target, text, attachments, reply_to);
        self.transmit(target, key);
        if let Some(view) = self.views.get_mut(&target) {
            view.go_to_end();
            view.new_after = None;
        }
    }

    fn send_edit(&mut self, target: MessageTarget, id: MessageId, text: &str) {
        let chat = self.model.chats.get(&target);
        let Some(message) = chat.and_then(|c| c.get(id)) else {
            self.composers.entry(target).or_default().back_to_new();
            return;
        };
        if text.is_empty() && message.attachments.is_empty() {
            return self.say("Pour supprimer ce message : ↑ puis d");
        }
        if text == message.body {
            self.composers.entry(target).or_default().back_to_new();
            return;
        }
        let msg = ClientMsg::EditMessage {
            message: id,
            body: text.into(),
        };
        self.ask(msg, move |app, answer| match answer {
            Ok(_) => {
                let composer = app.composers.entry(target).or_default();
                if composer.mode == Mode::Edit(id) {
                    composer.back_to_new();
                }
            }
            Err(e) => app.complain(e.text),
        });
    }

    /// Give a message already on the screen to the server.
    fn transmit(&mut self, target: MessageTarget, key: u64) {
        let chat = self.model.chats.get(&target);
        let Some(o) = chat.and_then(|c| c.outgoing.iter().find(|o| o.key == key)) else {
            return;
        };
        let msg = ClientMsg::SendMessage {
            target,
            body: o.body.clone(),
            attachments: o.attachments.clone(),
            reply_to: o.reply_to,
        };
        if !self.online() {
            self.unsent.insert(key);
            let why = "hors ligne, il partira au retour de la connexion".into();
            return self.model.failed(target, key, why);
        }
        self.unsent.remove(&key);
        self.model.retrying(target, key);
        self.ask(msg, move |app, answer| match answer {
            Ok(_) => {
                app.model.settle(target, key);
            }
            Err(e) if e.lost => {
                let why = "la connexion a été perdue pendant l'envoi".into();
                app.model.failed(target, key, why);
            }
            Err(e) => app.model.failed(target, key, e.text),
        });
    }

    /// Send what was written while offline.
    fn send_unsent(&mut self) {
        let mut waiting: Vec<(u64, MessageTarget)> = self
            .model
            .chats
            .iter()
            .flat_map(|(t, c)| c.outgoing.iter().map(|o| (o.key, *t)))
            .filter(|(key, _)| self.unsent.contains(key))
            .collect();
        waiting.sort_unstable_by_key(|(key, _)| *key);
        for (key, target) in waiting {
            self.transmit(target, key);
        }
    }

    // --- Files -----------------------------------------------------------

    /// Send a file, to go with the message being written. Returns its number, to
    /// take it back.
    fn attach(&mut self, path: PathBuf) -> Option<u64> {
        match self.try_attach(path) {
            Ok(key) => Some(key),
            Err(why) => {
                self.complain(why);
                None
            }
        }
    }

    fn try_attach(&mut self, path: PathBuf) -> Result<u64, String> {
        let allowed = self
            .current
            .filter(|t| self.may_in(*t, Permissions::ATTACH_FILES) && self.may_write());
        let Some(target) = allowed else {
            return Err("Vous ne pouvez pas joindre de fichiers ici.".into());
        };
        let Some(link) = self.link.as_ref().filter(|_| self.online()) else {
            return Err("Hors ligne : les fichiers ne peuvent pas partir.".into());
        };
        let size = match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) => return Err("Ce n'est pas un fichier.".into()),
            Err(e) => return Err(format!("{} : {}", path.display(), plain_io(&e))),
        };
        let max = link
            .info
            .as_ref()
            .map_or(u64::MAX, |i| i.max_attachment_bytes);
        if size > max {
            let max = when::size(max);
            return Err(format!(
                "Ce serveur n'accepte pas plus de {max} par fichier."
            ));
        }
        if size == 0 {
            return Err("Ce fichier est vide.".into());
        }
        let remote = link.remote.clone();
        self.last_request += 1;
        let key = self.last_request;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let composer = self.composers.entry(target).or_default();
        if composer.files.len() >= MAX_FILES {
            return Err(format!("Pas plus de {MAX_FILES} fichiers par message."));
        }
        let wanted = Arc::new(());
        let still_wanted = Arc::downgrade(&wanted);
        composer.files.push(Staged {
            key,
            name: name.unwrap_or_default(),
            size,
            state: StagedState::Sending(0),
            wanted,
        });
        let events = self.events.clone();
        tokio::spawn(async move {
            let progress = {
                let events = events.clone();
                let pace = Pace::new();
                move |sent, _| {
                    if pace.due() {
                        let _ = events.try_send(AppEvent::Uploading(target, key, sent));
                    }
                    still_wanted.strong_count() > 0
                }
            };
            let result = remote.upload(&path, progress).await;
            let result = result.map_err(|e| explain_transfer(&e));
            let _ = events.send(AppEvent::Uploaded(target, key, result)).await;
        });
        Ok(key)
    }

    /// Take back a file that was to go with the message being written.
    fn detach(&mut self, key: u64) {
        if let Some(composer) = self.composer() {
            composer.files.retain(|f| f.key != key);
            composer.waiting = false;
        }
    }

    fn uploaded(&mut self, target: MessageTarget, key: u64, result: Result<Attachment, String>) {
        let Some(file) = self.staged(target, key) else {
            return; // removed meanwhile
        };
        file.state = match result {
            Ok(a) => StagedState::Ready(a),
            Err(why) => {
                let text = format!("{} n'a pas pu partir : {why}", file.name);
                file.state = StagedState::Failed(why);
                if let Some(c) = self.composers.get_mut(&target) {
                    c.waiting = false;
                }
                return self.complain(text);
            }
        };
        let composer = self.composers.entry(target).or_default();
        if composer.waiting && composer.files_ready() {
            let here = self.current.replace(target);
            self.send();
            self.current = here;
        }
    }

    /// Where an attachment is on this device, once received. It comes before others if
    /// it is `urgent`; `progress` is told how many bytes came, and how many there are.
    fn fetch(
        &self,
        message: MessageId,
        a: Attachment,
        urgent: bool,
        progress: impl Fn(u64, u64) + Send,
    ) -> Option<impl Future<Output = Result<PathBuf, TransferError>>> {
        let remote = self.link.as_ref()?.remote.clone();
        let folder = self.paths.cache.join("images");
        let permits = (!urgent).then(|| self.fetching.clone());
        Some(async move {
            // It becomes a file name: let it be what it should.
            if a.hash.len() != 64 || !a.hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(TransferError::Corrupted);
            }
            let path = folder.join(&a.hash);
            let known = std::fs::metadata(&path).is_ok_and(|m| m.len() == a.size);
            if known {
                pictures::touch(&path);
            } else {
                private_folder(&folder)?;
                let _permit = match permits {
                    Some(permits) => permits.acquire_owned().await.ok(),
                    None => None,
                };
                remote.download(message, &a.hash, &path, progress).await?;
            }
            Ok(path)
        })
    }

    /// Fetch and decode the previews drawing asked for.
    fn load_previews(&mut self) {
        let Some(pixels) = self.pictures.pixels else {
            return;
        };
        if !self.online() {
            return;
        }
        for (message, a) in self.pictures.take_wanted() {
            let hash = a.hash.clone();
            let Some(fetch) = self.fetch(message, a, false, |_, _| {}) else {
                continue;
            };
            let fit = pixels.metrics.box_pixels(60, 14);
            let (events, background) = (self.events.clone(), self.theme.bg);
            tokio::spawn(async move {
                let shown = match fetch.await {
                    Ok(path) => decode(path, fit, background, pixels).await,
                    Err(e) => Err(explain_transfer(&e)),
                };
                let _ = events.send(AppEvent::Previewed(hash, shown)).await;
            });
        }
    }

    /// Save a message's attachments in the folder for received files.
    fn save(&mut self, message: MessageId) {
        let chat = self.current.and_then(|t| self.model.chats.get(&t));
        let Some(m) = chat.and_then(|c| c.get(message)) else {
            return;
        };
        self.save_files(message, m.attachments.clone());
    }

    /// Save these files of a message.
    fn save_files(&mut self, message: MessageId, files: Vec<Attachment>) {
        let Some(link) = self.link.as_ref().filter(|_| self.online()) else {
            return self.complain("Hors ligne : impossible de recevoir des fichiers.");
        };
        let remote = link.remote.clone();
        let folder = if self.config.downloads.is_empty() {
            self.paths.downloads.clone()
        } else {
            config::expand_home(&self.config.downloads)
        };
        let id = self.toast("Réception…", false, Duration::from_secs(3600));
        let events = self.events.clone();
        tokio::spawn(async move {
            let mut last = Err("rien à enregistrer".to_string());
            for a in files {
                let path = free_path(&folder, &a.name);
                let progress = {
                    let (events, name) = (events.clone(), a.name.clone());
                    let pace = Pace::new();
                    move |got: u64, total: u64| {
                        if pace.due() {
                            let percent = got * 100 / total.max(1);
                            let text = format!("Réception de {name} : {percent} %");
                            let _ = events.try_send(AppEvent::Saving(id, text));
                        }
                    }
                };
                last = match remote.download(message, &a.hash, &path, progress).await {
                    Ok(()) => Ok(path),
                    Err(e) => Err(format!("{} : {}", a.name, explain_transfer(&e))),
                };
                if last.is_err() {
                    break;
                }
            }
            let _ = events.send(AppEvent::Saved(id, last)).await;
        });
    }

    // --- Words from the program ------------------------------------------

    fn toast(&mut self, text: impl Into<String>, bad: bool, lasts: Duration) -> u64 {
        self.last_request += 1;
        let id = self.last_request;
        let text = text.into();
        // The same thing said twice shows once.
        self.toasts.retain(|t| t.text != text);
        self.toasts.push(Toast {
            id,
            text,
            about: None,
            bad,
            until: Instant::now() + lasts,
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        id
    }

    /// Say something.
    fn say(&mut self, text: impl Into<String>) {
        self.toast(text, false, TOAST);
    }

    /// Say that something went wrong.
    fn complain(&mut self, text: impl AsRef<str>) {
        let text = sentence(text.as_ref());
        self.toast(text, true, TOAST + Duration::from_secs(3));
    }

    fn progress(&mut self, id: u64, text: String) {
        if let Some(t) = self.toasts.iter_mut().find(|t| t.id == id) {
            t.text = text;
        }
    }

    // --- Keys ------------------------------------------------------------

    fn close_all(&mut self) {
        // A question that came by itself is not about what was open.
        let unasked = self.update.unasked;
        self.layers.retain(|l| Some(l.id) == unasked);
        self.closed_all = true;
    }

    /// The top dialog closed: if nothing is left where something must be, say
    /// where to begin.
    fn dialog_closed(&mut self) {
        if self.signed_in || !self.layers.is_empty() || self.probing.is_some() {
            return;
        }
        match &self.link {
            None => self.choose_server(),
            Some(_) if self.online() && !self.syncing => self.open_form(FormKind::Login),
            Some(_) => {}
        }
    }

    fn on_key(&mut self, mut key: Key) {
        self.seeking = None;
        // Ctrl+C is a habit; it must do something sensible everywhere.
        if key == Key::new(KeyCode::Char('c'), Modifiers::CTRL) {
            if self.layers.is_empty() {
                return self.interrupt();
            }
            key = Key::new(KeyCode::Esc, Modifiers::NONE);
        }
        self.give_way(Some(key));
        let action = self.keymap.action(key);
        if !self.layers.is_empty() {
            let choosing_key =
                matches!(self.layers.last().map(|l| &l.dialog), Some(Dialog::Key(_)));
            let from_anywhere = matches!(
                action,
                Some(
                    Action::Quit
                        | Action::ToggleMute
                        | Action::ToggleDeafen
                        | Action::ToggleCall
                        | Action::ToggleCamera
                        | Action::ToggleScreen
                )
            );
            if let (true, false, Some(action)) = (from_anywhere, choosing_key, action) {
                return self.act(action);
            }
            self.closed_all = false;
            self.dialog_key(key);
            for after in std::mem::take(&mut self.after_key) {
                after(self);
            }
            return;
        }
        if !self.signed_in {
            return self.waiting_key(key, action);
        }
        self.settle_focus();
        let helped =
            self.focus == Focus::Composer && self.composer().is_some_and(|c| c.help_key(key));
        if helped {
            return self.composed();
        }
        if let Some(action) = action {
            return self.act(action);
        }
        if key == Key::new(KeyCode::Esc, Modifiers::NONE) && self.ringing.take().is_some() {
            return;
        }
        let used = match self.focus {
            Focus::Sidebar => self.sidebar_key(key),
            Focus::Members => self.members_key(key),
            Focus::Chat if self.stage_is_shown() => self.stage_key(key),
            Focus::Chat => self.chat_key(key),
            Focus::Composer => self.composer_key(key),
        };
        if !used && self.focus != Focus::Composer {
            match key.code {
                KeyCode::Char('?') => self.act(Action::Help),
                KeyCode::Char('/') => self.act(Action::Palette),
                KeyCode::Char('i') => self.focus = Focus::Composer,
                _ => {}
            }
        }
    }

    /// Keys while connecting.
    fn waiting_key(&mut self, key: Key, action: Option<Action>) {
        match (key.code, action) {
            (_, Some(Action::Quit)) => self.act(Action::Quit),
            (_, Some(Action::Help)) => self.act(Action::Help),
            (KeyCode::Esc, _) => self.leave_server(),
            (KeyCode::Enter, _) => {
                if let Some(link) = &self.link {
                    link.remote.reconnect_now();
                }
            }
            _ => {}
        }
    }

    fn interrupt(&mut self) {
        let quit = self.keymap.key_of(Action::Quit);
        let cleared = self.focus == Focus::Composer
            && self.composer().is_some_and(|c| {
                let full = !c.editor.is_empty();
                if full {
                    c.editor.set("");
                    c.completion = None;
                }
                full
            });
        if !cleared {
            self.say(format!("Pour quitter : {quit}"));
        }
    }

    fn chat_key(&mut self, key: Key) -> bool {
        if !key.mods.is_empty() {
            return false;
        }
        let selected = self.with_view(|v, _| v.selected).flatten();
        match key.code {
            KeyCode::Up => {
                self.with_view(|v, l| v.choose(l, false));
            }
            KeyCode::Down => {
                if self.with_view(|v, l| v.choose(l, true)) != Some(true) {
                    self.leave_messages();
                }
            }
            KeyCode::Home => {
                self.with_view(|v, l| v.go_to_start(l));
            }
            KeyCode::End => {
                self.with_view(|v, _| v.go_to_end());
            }
            KeyCode::Esc => self.leave_messages(),
            KeyCode::Left => self.focus_on(Focus::Sidebar),
            KeyCode::Right => self.focus_on(Focus::Members),
            KeyCode::Enter | KeyCode::Char(' ') => {
                let Some(item) = selected else { return true };
                let items = self.item_menu(item);
                // Enter does the obvious, when there is an obvious.
                let obvious = items
                    .iter()
                    .find(|i| matches!(i.command, Command::View(..) | Command::Retry(_)));
                match obvious.filter(|_| key.code == KeyCode::Enter) {
                    Some(item) => self.run(item.command.clone()),
                    None => self.open_menu("Ce message", items),
                }
            }
            KeyCode::Delete | KeyCode::Char(_) => {
                let letter = match key.code {
                    KeyCode::Char(c) => c,
                    _ => 'd',
                };
                let items = selected.map(|i| self.item_menu(i)).unwrap_or_default();
                match items.into_iter().find(|i| i.key == letter) {
                    Some(item) => self.run(item.command),
                    None => return false,
                }
            }
            _ => return false,
        }
        true
    }

    /// Back from the messages to what is being written.
    fn leave_messages(&mut self) {
        self.with_view(|v, _| v.unselect());
        self.focus = Focus::Composer;
    }

    fn composer_key(&mut self, key: Key) -> bool {
        let ctrl = key.mods == Modifiers::CTRL;
        let plain = key.mods.is_empty();
        let Some(target) = self.current else {
            self.focus = Focus::Sidebar;
            return false;
        };
        let composer = self.composers.entry(target).or_default();
        match key.code {
            KeyCode::Enter if plain => self.send(),
            KeyCode::Up if plain && composer.editor.is_empty() => self.focus_on(Focus::Chat),
            KeyCode::Char('x') if ctrl => {
                match composer.files.pop() {
                    Some(f) => {
                        composer.waiting = false;
                        self.say(format!("{} retiré", f.name));
                    }
                    None => return false,
                };
            }
            KeyCode::Esc => {
                if !composer.back_to_new() {
                    self.with_view(|v, _| v.go_to_end());
                }
            }
            _ => {
                if !self.may_write() {
                    return false;
                }
                let composer = self.composers.entry(target).or_default();
                if !composer.editor.key(key) {
                    return false;
                }
                self.composed();
            }
        }
        true
    }

    fn on_paste(&mut self, text: &str) {
        self.give_way(None);
        if self.dialog_paste(text) || !self.signed_in {
            return;
        }
        self.focus = Focus::Composer;
        if let Some(path) = files::pasted_file(text) {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            let item = |key, label: &str, command| command::MenuItem {
                key,
                label: label.into(),
                command,
            };
            let items = vec![
                item('j', "Joindre ce fichier", Command::Attach(path)),
                item(
                    'c',
                    "Coller son chemin",
                    Command::Insert(text.trim().into()),
                ),
            ];
            return self.open_menu(name.unwrap_or_default(), items);
        }
        if !self.may_write() {
            return;
        }
        if let Some(composer) = self.composer() {
            composer.editor.insert(text);
            self.composed();
        }
    }

    // --- Panels ----------------------------------------------------------

    fn focus_on(&mut self, focus: Focus) {
        if !self.panels().contains(&focus) {
            return;
        }
        self.focus = focus;
        match focus {
            Focus::Chat if self.stage_is_shown() => self.enter_stage(),
            Focus::Chat => {
                self.with_view(|v, l| {
                    if v.selected.is_none() {
                        v.choose(l, false);
                    }
                });
            }
            Focus::Sidebar => self.sidebar.selected = None,
            _ => {}
        }
    }

    /// Straight to a part of the screen, from any other.
    fn jump(&mut self, to: Focus) {
        let missing = to == Focus::Members && self.people_here().is_empty();
        if self.focus == to || missing {
            return;
        }
        if self.focus == Focus::Chat {
            self.with_view(|v, _| v.unselect());
            self.leave_full();
        }
        if to == Focus::Sidebar {
            // Even hidden: it shows until the keyboard leaves it.
            self.focus = to;
        }
        self.focus_on(to);
    }

    fn next_panel(&mut self, back: bool) {
        let panels = self.panels();
        let at = panels.iter().position(|p| *p == self.focus).unwrap_or(0);
        let step = if back { panels.len() - 1 } else { 1 };
        if self.focus == Focus::Chat {
            self.with_view(|v, _| v.unselect());
        }
        self.focus_on(panels[(at + step) % panels.len()]);
    }

    // --- Commands --------------------------------------------------------

    /// What a key does from anywhere.
    fn act(&mut self, action: Action) {
        if !self.signed_in && !matches!(action, Action::Help | Action::Quit) {
            return;
        }
        match action {
            Action::Help => self.show_help(),
            Action::Palette => self.open_browse(BrowseKind::Palette),
            Action::NextPanel => self.next_panel(false),
            Action::PrevPanel => self.next_panel(true),
            Action::FocusMessages => self.jump(Focus::Chat),
            Action::FocusSidebar => self.jump(Focus::Sidebar),
            Action::FocusComposer => self.jump(Focus::Composer),
            Action::FocusMembers => self.jump(Focus::Members),
            Action::NextChat => self.neighbour(1),
            Action::PrevChat => self.neighbour(-1),
            Action::NextUnread => self.next_unread(),
            Action::ScrollUp => {
                self.with_view(|v, l| v.page(l, false));
            }
            Action::ScrollDown => {
                self.with_view(|v, l| v.page(l, true));
            }
            Action::Attach => {
                if self.may_write() {
                    self.focus = Focus::Composer;
                    self.choose_file();
                }
            }
            Action::ToggleSidebar => {
                let needed = self.is_narrow() || self.current.is_none();
                self.show_sidebar = !self.show_sidebar || needed;
                if needed {
                    self.focus_on(Focus::Sidebar);
                } else if !self.show_sidebar && self.focus == Focus::Sidebar {
                    self.focus = Focus::Composer;
                }
            }
            Action::ToggleMembers => {
                self.show_members = !self.show_members || !self.room_for_members();
                if !self.room_for_members() {
                    self.focus_on(Focus::Members);
                } else if !self.show_members && self.focus == Focus::Members {
                    self.focus = Focus::Composer;
                }
            }
            Action::ToggleCallView => match &self.call {
                Some(call) if self.current != Some(call.target) => {
                    let target = call.target;
                    self.open(target);
                    self.show_call = true;
                }
                Some(_) => {
                    self.show_call = !self.show_call;
                    if self.focus == Focus::Chat {
                        self.leave_messages();
                    }
                }
                None => self.say("Vous n'êtes dans aucun appel"),
            },
            Action::ToggleMute => self.toggle_mute(),
            Action::ToggleDeafen => self.toggle_deafen(),
            Action::ToggleCamera => self.toggle_video(VideoSource::Camera),
            Action::ToggleScreen => self.toggle_video(VideoSource::Screen),
            Action::ToggleCall => {
                if let Some(command) = self.call_command() {
                    self.run(command);
                }
            }
            Action::Quit => self.quit(),
        }
    }

    /// What quitting would undo, if anything.
    fn would_be_lost(&self) -> Option<&'static str> {
        let unsent = self.composers.values().any(|c| !c.is_empty());
        let mut open = self.layers.iter().map(|l| &l.dialog);
        let filling = open.any(|d| matches!(d, Dialog::Form(_, form) if form.typed));
        match (self.call.is_some(), unsent, filling) {
            (true, ..) => Some("Vous êtes dans un appel : il se terminera pour vous."),
            (_, true, _) => Some("Un message que vous écriviez n'est pas envoyé : il sera perdu."),
            (.., true) => Some("Ce que vous remplissiez sera perdu."),
            _ => None,
        }
    }

    fn quit(&mut self) {
        match self.would_be_lost() {
            Some(text) => self.ask_to_quit(text),
            None => self.effects.push(Effect::Quit),
        }
    }

    fn ask_to_quit(&mut self, text: &str) {
        let asked = matches!(
            self.layers.last().map(|l| &l.dialog),
            Some(Dialog::Form(FormKind::Question(q), _)) if q.then == Command::Quit
        );
        if asked {
            // The same key twice is an answer.
            return self.effects.push(Effect::Quit);
        }
        self.question(Question {
            title: "Quitter Ova ?".into(),
            text: text.into(),
            yes: "Quitter".into(),
            danger: false,
            then: Command::Quit,
        });
    }

    /// Do something, wherever it was asked from.
    fn run(&mut self, command: Command) {
        match command {
            Command::Act(action) => self.act(action),
            Command::Open(target) => self.open(target),
            Command::WriteTo(user) => self.write_to(user),
            Command::Form(kind) => self.open_form(kind),
            Command::Browse(kind) => self.open_browse(kind),
            Command::Menu(title, items) => self.open_menu(title, items),
            Command::Ask(question) => self.question(*question),
            Command::Do(msg, done) => self.ask(*msg, move |app, answer| match answer {
                Ok(_) => {
                    if !done.is_empty() {
                        app.say(done);
                    }
                    app.refresh_lists();
                }
                Err(e) => app.complain(e.text),
            }),
            Command::Call(target) => self.toggle_call(target),
            Command::Sound => self.open_sound(),
            Command::Quality(quality) => self.choose_quality(quality),
            Command::Zoom { full: false } => self.zoom_in(),
            Command::Zoom { full: true } => self.zoom_full(),
            Command::Profile(user, server) => self.show_profile(user, server),
            Command::Mention(user) => {
                if let Some(handle) = self.model.users.get(&user).map(|u| u.handle.clone()) {
                    self.insert(&format!("@{handle} "));
                }
            }
            Command::Insert(text) => self.insert(&text),
            Command::Attach(path) => {
                self.attach(path);
            }
            Command::Reply(id) => {
                self.close_all();
                self.leave_messages();
                if let Some(c) = self.composer() {
                    c.reply(id);
                }
            }
            Command::Edit(id) => {
                let chat = self.current.and_then(|t| self.model.chats.get(&t));
                let body = chat.and_then(|c| c.get(id)).map(|m| m.body.clone());
                self.close_all();
                self.leave_messages();
                if let (Some(body), Some(c)) = (body, self.composer()) {
                    c.edit(id, &body);
                }
            }
            Command::GoTo(id) => self.seek(id, 0),
            Command::View(id, index) => self.view(id, index),
            Command::Save(id) => self.save(id),
            Command::Retry(key) => {
                if let Some(target) = self.current {
                    self.transmit(target, key);
                    self.leave_messages();
                }
            }
            Command::Abandon(key) => {
                if let Some(target) = self.current {
                    self.model.settle(target, key);
                    self.unsent.remove(&key);
                    self.leave_messages();
                }
            }
            Command::Copy(text, said) => {
                self.effects.push(Effect::Copy(text));
                self.say(said);
            }
            Command::Link(url) => {
                self.say(format!("Ouverture de {url}"));
                self.effects.push(Effect::Open(url));
            }
            Command::MarkRead(target) => self.mark_all_read(target),
            Command::Connect(address) => self.go_to(address),
            Command::Trust(address, fingerprint) => self.connect(address, fingerprint),
            Command::ProbeAgain(address) => self.probe(address),
            Command::Forget(address) => {
                let place = config::address_only(&address);
                self.state
                    .servers
                    .retain(|s| config::address_only(&s.address) != place);
                self.save_state();
            }
            Command::Identity => self.show_identity(),
            Command::SwitchServer => self.leave_server(),
            Command::Logout => self.log_out(),
            Command::TwoFactor => self.open_form(if self.model.totp_enabled {
                FormKind::TotpDisable
            } else {
                FormKind::TotpBegin
            }),
            Command::Rebind(action) => {
                self.push(Dialog::Key(action));
            }
            Command::ResetKeys => {
                let mut config = self.config.clone();
                config.keys.clear();
                if let Err(e) = self.set_config(config) {
                    self.complain(e);
                }
            }
            Command::Update => self.update(),
            Command::Install => self.install_update(),
            Command::Restart => self.restart(),
            Command::Quit => self.effects.push(Effect::Quit),
        }
    }

    /// Write something in the message.
    fn insert(&mut self, text: &str) {
        self.close_all();
        self.leave_messages();
        if !self.may_write() {
            return;
        }
        if let Some(c) = self.composer() {
            c.editor.insert(text);
        }
    }

    /// Give an action the key just pressed. Returns whether to wait for another.
    fn bind_key(&mut self, action: Action, key: Key) -> bool {
        if key.code == KeyCode::Esc && key.mods.is_empty() {
            return false;
        }
        let name = key_name(key);
        let alone = key.mods.is_empty() || key.mods == Modifiers::SHIFT;
        let writes = matches!(key.code, KeyCode::Char(_))
            || matches!(
                key.code,
                KeyCode::Enter
                    | KeyCode::Backspace
                    | KeyCode::Delete
                    | KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Home
                    | KeyCode::End
            );
        if alone && writes {
            self.complain(format!("{name} sert à écrire : ajoutez Ctrl ou Alt."));
            return true;
        }
        if let Err(e) = parse_key(&name) {
            self.complain(e);
            return true;
        }
        let taken = self.keymap.action(key).filter(|a| *a != action);
        let mut config = self.config.clone();
        // The one that had it, if by choice, has none now.
        config.keys.retain(|_, k| parse_key(k) != Ok(key));
        config.keys.insert(action.name().into(), name.clone());
        if let Err(e) = self.set_config(config) {
            self.complain(e);
        } else if let Some(other) = taken {
            self.say(format!("{name} ne sert plus à : {}", other.label()));
        }
        false
    }

    /// Change the preferences, here and in their file.
    fn set_config(&mut self, config: Config) -> Result<(), String> {
        let keymap = config.keymap()?;
        config.save(&self.paths.config).map_err(|e| e.to_string())?;
        if config.images != self.config.images {
            self.effects.push(Effect::Images(config.image_tier()));
        }
        if let Some(call) = self
            .call
            .as_ref()
            .filter(|_| config.audio != self.config.audio)
        {
            call.live.set_audio(config.audio.clone());
        }
        self.keymap = keymap;
        self.theme = config.palette();
        self.config = config;
        if let Some(pixels) = self.terminal.pixels {
            let shown = pixels.tier.can_image() && self.config.previews;
            self.pictures.pixels = shown.then_some(pixels);
        }
        self.pictures.clear();
        Ok(())
    }

    fn save_state(&mut self) {
        self.state_changed = true;
        self.write_state();
    }

    fn write_state(&mut self) -> JoinHandle<()> {
        self.state_changed = false;
        self.memory.set(self.state.clone());
        let (memory, events) = (self.memory.clone(), self.events.clone());
        tokio::task::spawn_blocking(move || {
            if let Err(e) = memory.write() {
                tracing::warn!("{e}");
                let _ = events.try_send(AppEvent::Forgotten(e.to_string()));
            }
        })
    }

    fn show_profile(&mut self, user: u64, server: Option<ServerId>) {
        let Some(profile) = self.model.users.get(&user).cloned() else {
            return;
        };
        let base = self.theme.on_panel();
        let dim = base.fg(self.theme.dim);
        let line = |t: String, style| ova_ui::Line::new().with(t, style);
        let online = self.model.online.contains(&user);
        let mut lines = vec![
            line(format!("@{}", profile.handle), base.fg(self.theme.accent)),
            line(
                if online {
                    "● en ligne"
                } else {
                    "○ hors ligne"
                }
                .into(),
                base.fg(if online {
                    self.theme.ok
                } else {
                    self.theme.dim
                }),
            ),
        ];
        let details = server.and_then(|s| self.model.details(s));
        if let Some((d, m)) = details.and_then(|d| Some((d, d.member(user)?))) {
            if let Some(nickname) = &m.nickname {
                lines.push(line(format!("Ici : {nickname}"), base));
            }
            let roles: Vec<&str> = m
                .roles
                .iter()
                .filter_map(|r| d.role(*r))
                .filter(|r| r.position > 0)
                .map(|r| r.name.as_str())
                .collect();
            if !roles.is_empty() {
                lines.push(line(format!("Rôles : {}", roles.join(", ")), base));
            }
        }
        let shared: Vec<&str> = self
            .model
            .guilds
            .iter()
            .filter(|g| g.details.as_ref().is_some_and(|d| d.member(user).is_some()))
            .map(|g| g.summary.name.as_str())
            .collect();
        if !shared.is_empty() && user != self.model.my_id() {
            lines.push(line(format!("En commun : {}", shared.join(", ")), dim));
        }
        let items = self.member_menu(user, server);
        self.open_page(Page {
            title: profile.display_name,
            lines,
            items: items.into_iter().filter(|i| i.key != 'p').collect(),
            ..Page::default()
        });
    }

    fn show_help(&mut self) {
        let base = self.theme.on_panel();
        let accent = base.fg(self.theme.accent);
        let mut lines = Vec::new();
        let title = |lines: &mut Vec<ova_ui::Line>, text: &str| {
            if !lines.is_empty() {
                lines.push(ova_ui::Line::new());
            }
            let style = base.with(ova_term::Attrs::BOLD);
            lines.push(ova_ui::Line::new().with(text, style));
        };
        let row = |lines: &mut Vec<ova_ui::Line>, key: &str, text: &str| {
            let pad = 18_usize.saturating_sub(ova_term::text::width(key));
            let line = ova_ui::Line::new()
                .with(format!("  {key}{}", " ".repeat(pad)), accent)
                .with(text, base);
            lines.push(line);
        };
        title(&mut lines, "Partout");
        for action in Action::ALL {
            let key = self.keymap.key_of(*action);
            if !key.is_empty() {
                row(&mut lines, &key, action.label());
            }
        }
        title(&mut lines, "En écrivant");
        for (key, text) in [
            ("Entrée", "Envoyer"),
            ("Maj ou Alt+Entrée", "Aller à la ligne (Ctrl+J partout)"),
            ("@", "Mentionner quelqu'un : Tab complète"),
            (":", "Insérer un émoji par son nom : Tab complète"),
            ("↑", "Choisir un message (si rien n'est écrit)"),
            ("Ctrl+X", "Retirer le dernier fichier joint"),
            ("Alt+Z, Alt+Y", "Annuler, refaire"),
            ("Ctrl+W, Ctrl+U", "Effacer un mot, effacer la ligne"),
            ("Échap", "Abandonner une réponse, revenir en bas"),
        ] {
            row(&mut lines, key, text);
        }
        title(&mut lines, "Sur un message, une conversation, une personne");
        for (key, text) in [
            ("↑ ↓", "Choisir"),
            ("Espace", "Tout ce qu'on peut en faire"),
            ("Entrée", "Ouvrir : la conversation, l'image, le menu"),
            ("une lettre", "Directement un choix du menu (r : répondre…)"),
            ("← →", "Plier ou déplier un serveur, changer de zone"),
        ] {
            row(&mut lines, key, text);
        }
        title(&mut lines, "Dans un appel");
        for (key, text) in [
            ("← ↑ ↓ →", "Choisir une personne, ou l'écran qu'elle montre"),
            ("Entrée", "L'agrandir, ou revenir"),
            ("f", "Lui donner toute la fenêtre, ou revenir"),
            ("Espace", "Tout ce qu'on peut en faire"),
        ] {
            row(&mut lines, key, text);
        }
        title(&mut lines, "Devant une vidéo ou un son");
        for (key, text) in [
            ("Espace", "Pause, reprendre, recommencer"),
            ("← →", "5 secondes en arrière, en avant ; 30 avec Maj"),
            ("Début, 0 à 9", "Au début, puis de dixième en dixième"),
            ("↑ ↓, m", "Plus fort, moins fort, muet"),
            ("n, p", "Fichier suivant, précédent"),
            ("s", "Enregistrer ce fichier"),
        ] {
            row(&mut lines, key, text);
        }
        title(&mut lines, "Mise en forme des messages");
        for (key, text) in [
            ("**gras**", "gras"),
            ("*italique*", "italique"),
            ("__souligné__", "souligné"),
            ("~~barré~~", "barré"),
            ("`code`", "code ; ``` avant et après pour plusieurs lignes"),
            ("> texte", "citation"),
        ] {
            row(&mut lines, key, text);
        }
        title(&mut lines, "Ici");
        let server = self.link.as_ref().map(Link::name).unwrap_or_default();
        let images = match self.terminal.pixels.map_or(ImageTier::None, |p| p.tier) {
            ImageTier::None => "non : elles s'enregistrent comme des fichiers".into(),
            ImageTier::HalfBlock => "en blocs de couleur".into(),
            tier => format!("oui ({})", tier.label()),
        };
        let video = if self.terminal.video { "oui" } else { "non" };
        for (what, text) in [
            ("Serveur", server.as_str()),
            ("Images", &images),
            ("Vidéos", video),
        ] {
            row(&mut lines, what, text);
        }
        self.open_page(Page {
            title: "Aide".into(),
            lines,
            ..Page::default()
        });
    }
}

/// Create a folder that is the user's alone.
fn private_folder(folder: &std::path::Path) -> std::io::Result<()> {
    if folder.is_dir() {
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)
}
