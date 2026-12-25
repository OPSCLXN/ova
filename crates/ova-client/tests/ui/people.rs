//! A server, and people in front of Ova: keys in, screen out.

use std::collections::BTreeMap;
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ova_auth::{token, SecretKey};
use ova_client::app::{App, AppEvent, Effect, Renewal, Setup};
use ova_client::keymap::parse_key;
use ova_client::model::Guild;
use ova_client::{Config, KnownServer, Paths, State};
use ova_net::{tls, Identity, Server, ServerAddr};
use ova_proto::{MessageTarget, Permissions, Secret, VideoSource};
use ova_server::db::CreateUser;
use ova_server::limits::Limits;
use ova_server::{serve, Capacity, Db, LogMailer, ServerError, Service, Settings};
use ova_store::BlobStore;
use ova_term::{
    CellMetrics, Event, ImageTier, Key, KeyCode, Modifiers, Pixels, Placement, Rect, Rgb, Size,
    Surface,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::cinema::{Cinema, PORTAL};
use crate::sound::Studio;

pub const PASSWORD: &str = "un bon mot de passe";

/// Only a failing test waits this long: a busy machine must not make one fail.
pub const SOON: Duration = Duration::from_secs(40);

type Serving = JoinHandle<Result<(), ServerError>>;

pub struct TestServer {
    pub identity: Identity,
    pub mailer: Arc<LogMailer>,
    pub service: Service,
    pub db: Db,
    pub addr: ServerAddr,
    local: SocketAddr,
    running: Option<(oneshot::Sender<()>, Serving)>,
    /// Keeps the port while the server is stopped: that of another test must not
    /// answer in its place.
    kept: Option<UdpSocket>,
    dir: PathBuf,
}

impl TestServer {
    pub fn start() -> Self {
        Self::with(Settings {
            require_email: false,
            ..Settings::default()
        })
    }

    pub fn with(settings: Settings) -> Self {
        Self::with_limits(settings, Limits::default())
    }

    pub fn with_limits(settings: Settings, limits: Limits) -> Self {
        let dir = temporary("serveur");
        let mailer = Arc::new(LogMailer::new());
        let db = Db::in_memory().unwrap();
        let service = Service::with_limits(
            db.clone(),
            BlobStore::open(dir.join("blobs")).unwrap(),
            mailer.clone(),
            SecretKey::generate(),
            settings,
            limits,
        );
        let mut s = Self {
            identity: tls::self_signed(vec!["ova".into()]).unwrap(),
            mailer,
            service,
            db,
            addr: ServerAddr::new("127.0.0.1", 0),
            local: "127.0.0.1:0".parse().unwrap(),
            running: None,
            kept: None,
            dir,
        };
        s.resume();
        s
    }

    /// (Re)start on the same port, with the same data.
    pub fn resume(&mut self) {
        self.kept = None;
        let server = (0..100)
            .find_map(|_| {
                Server::bind(self.local, &self.identity)
                    .map_err(|_| std::thread::sleep(Duration::from_millis(20)))
                    .ok()
            })
            .expect("the port is free again");
        self.local = server.local_addr().unwrap();
        self.addr.port = self.local.port();
        let (stop, stopped) = oneshot::channel();
        let service = self.service.clone();
        let task = tokio::spawn(serve(server, service, Capacity::default(), async {
            let _ = stopped.await;
        }));
        self.running = Some((stop, task));
    }

    pub async fn stop(&mut self) {
        let (stop, task) = self.running.take().unwrap();
        let _ = stop.send(());
        timeout(SOON, task).await.unwrap().unwrap().unwrap();
        self.kept = UdpSocket::bind(self.local).ok();
    }

    /// Its address and fingerprint, as given to people.
    pub fn link(&self) -> ServerAddr {
        ServerAddr {
            fingerprint: Some(self.identity.fingerprint()),
            ..self.addr.clone()
        }
    }

    pub async fn id(&self, handle: &str) -> u64 {
        let profile = self.db.profile_by_handle(handle.into()).await;
        profile.unwrap().unwrap().id
    }

    /// An account made without going through the screens. It has no password: one uses
    /// it with [`TestServer::session`].
    pub async fn account(&self, handle: &str) -> u64 {
        let (email, handle) = (format!("{handle}@exemple.fr"), handle.to_string());
        let made = self
            .db
            .create_user(email, handle.clone(), handle, String::new(), false, now());
        match made.await.unwrap() {
            CreateUser::Ok(id) => id,
            other => panic!("{other:?}"),
        }
    }

    pub async fn session(&self, user: u64) -> Secret {
        let secret = token::generate_token();
        let kept = token::hash_token(&secret);
        let device = "essai".to_string();
        let made = self.db.create_session(user, kept, device, now()).await;
        made.unwrap();
        secret.into()
    }

    /// Another device of someone who already used it, and was in this conversation.
    pub async fn device(&self, user: u64, size: Size, last: Option<MessageTarget>) -> Person {
        let dir = temporary("client");
        let known = KnownServer {
            address: self.addr.clone(),
            fingerprint: self.identity.fingerprint(),
            name: "Ova".into(),
            email: String::new(),
            token: Some(self.session(user).await),
            last,
            collapsed: Vec::new(),
            volumes: BTreeMap::new(),
        };
        let state = State {
            servers: vec![known],
            ..State::default()
        };
        state.save(&Paths::within(&dir).state).unwrap();
        let mut p = Person::back(size, dir);
        p.app.start(None);
        p
    }

    /// Someone new, who just created their account.
    pub async fn person(&self, handle: &str, name: &str) -> Person {
        let mut p = Person::new(Size::new(110, 32));
        p.app.start(Some(self.link()));
        p.sign_up(handle, name).await;
        p.see("Bienvenue").await;
        p
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Milliseconds since 1970.
fn now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_millis() as i64
}

pub fn temporary(what: &str) -> PathBuf {
    let name = format!("ova-ui-{what}-{}", ova_auth::token::generate_token());
    let dir = std::env::temp_dir().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub struct Person {
    pub app: App,
    events: mpsc::Receiver<AppEvent>,
    pub surface: Surface,
    /// What was asked of the terminal so far.
    pub effects: Vec<Effect>,
    pub dir: PathBuf,
    pub studio: Studio,
    pub cinema: Cinema,
}

impl Drop for Person {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Person {
    /// In front of a window of this size, for the first time.
    pub fn new(size: Size) -> Self {
        Self::back(size, temporary("client"))
    }

    /// The same, with the files of an earlier time.
    pub fn back(size: Size, dir: PathBuf) -> Self {
        Self::with(size, dir, None)
    }

    /// The same, with new versions of the program to be had.
    pub fn with(size: Size, dir: PathBuf, renewal: Option<Renewal>) -> Self {
        let paths = Paths::within(&dir);
        let config = Config::load(&paths.config).unwrap();
        let state = State::load(&paths.state).unwrap();
        let (tx, events) = mpsc::channel(1024);
        let studio = Studio::default();
        let cinema = Cinema::default();
        let mut p = Self {
            app: App::new(Setup {
                paths,
                config,
                state,
                sound: Arc::new(studio.clone()),
                sight: Arc::new(cinema.clone()),
                renewal,
                events: tx,
            }),
            events,
            surface: Surface::new(size),
            effects: Vec::new(),
            dir,
            studio,
            cinema,
        };
        p.tier(ImageTier::Kitty);
        p
    }

    /// In a terminal that shows pictures this way.
    pub fn tier(&mut self, tier: ImageTier) {
        let metrics = CellMetrics { w: 10, h: 20 };
        self.app.set_terminal(
            Pixels {
                tier,
                metrics,
                largest: None,
                smooth: true,
            },
            tier.can_video(),
        );
    }

    pub fn no_pictures(&mut self) {
        self.tier(ImageTier::None);
    }

    pub async fn until_pictures(&mut self, count: usize) {
        let end = Instant::now() + SOON;
        while self.pictures() != count {
            assert!(Instant::now() < end, "{}", self.screen());
            self.wait(20).await;
        }
    }

    /// Close Ova, and open it again later with the same files.
    pub async fn restart(self) -> Self {
        self.restarted(None).await
    }

    /// The same, with new versions of the program to be had.
    pub async fn restart_with(self, renewal: Renewal) -> Self {
        self.restarted(Some(renewal)).await
    }

    async fn restarted(mut self, renewal: Option<Renewal>) -> Self {
        self.app.finish().await;
        let dir = std::mem::replace(&mut self.dir, PathBuf::from("/nowhere"));
        let size = self.surface.size();
        drop(self);
        Self::with(size, dir, renewal)
    }

    pub async fn sign_up(&mut self, handle: &str, name: &str) {
        self.see("Se connecter").await;
        self.press("tab tab tab enter");
        self.see("Créer un compte sur").await;
        self.write(&format!("{handle}@exemple.fr"));
        self.press("enter");
        self.write(name);
        self.press("enter");
        self.write(handle);
        self.press("enter");
        self.write(PASSWORD);
        self.press("enter");
        self.write(PASSWORD);
        self.press("enter");
    }

    /// Press keys, named as in the preferences.
    pub fn press(&mut self, keys: &str) {
        for name in keys.split(' ') {
            let key = parse_key(name).unwrap();
            self.app.on_input(Event::Key(key));
            self.screen();
        }
    }

    /// Type a text.
    pub fn write(&mut self, text: &str) {
        for c in text.chars() {
            let key = Key::new(KeyCode::Char(c), Modifiers::NONE);
            self.app.on_input(Event::Key(key));
        }
        self.screen();
    }

    pub fn paste(&mut self, text: &str) {
        self.app.on_input(Event::Paste(text.into()));
        self.screen();
    }

    pub fn resize(&mut self, w: u16, h: u16) {
        let size = Size::new(w, h);
        self.surface.resize(size);
        self.app.on_input(Event::Resize(size));
        self.screen();
    }

    /// Look away, or back.
    pub fn look(&mut self, here: bool) {
        self.app.on_input(if here {
            Event::FocusGained
        } else {
            Event::FocusLost
        });
    }

    /// What is on the screen.
    pub fn screen(&mut self) -> String {
        let open = self.open_devices();
        self.app.draw(&mut self.surface);
        self.effects.extend(self.app.take_effects());
        let rows = 0..self.surface.size().h;
        let screen = rows
            .map(|y| self.surface.row_text(y))
            .collect::<Vec<_>>()
            .join("\n");
        self.nothing_is_open_unsaid(&open, &screen);
        screen
    }

    /// Microphones, cameras and screens at work for others too, by what the screen calls
    /// them.
    fn open_devices(&self) -> Vec<&'static str> {
        let microphones = self.studio.at_work();
        let microphone = microphones.iter().any(|id| id.starts_with("micro"));
        let films = self.cinema.at_work();
        let screen = |id: &&str| *id == PORTAL.0 || id.starts_with("ecran");
        let camera = films.iter().any(|id| !screen(id));
        let shared = films.iter().any(screen);
        let all = [
            (microphone, None, "micro"),
            (camera, Some(VideoSource::Camera), "caméra"),
            (shared, Some(VideoSource::Screen), "écran"),
        ];
        let others = all
            .iter()
            .filter(|(open, film, _)| *open && !self.app.is_trying(*film));
        others.map(|(.., name)| *name).collect()
    }

    /// Whatever is going on, not a single screen fails to say what is open on this
    /// computer: others may be hearing or seeing it.
    fn nothing_is_open_unsaid(&self, open: &[&str], screen: &str) {
        // « ♪ salon · 0:17 · micro ouvert · caméra », in shorter words where there is no room.
        let call = |l: &str| Some(l.split_once("♪ ")?.1.to_string());
        let said: Vec<String> = screen.lines().filter_map(call).collect();
        let is_said = |what: &&&str| {
            let names: &[&str] = match **what {
                "micro" => &[
                    "micro ouvert",
                    "micro coupé",
                    "son coupé",
                    "micro",
                    "muet",
                    "sourd",
                ],
                "caméra" => &["caméra", "cam"],
                other => &[other],
            };
            let mut words = said.iter().flat_map(|l| l.split(" · "));
            // In whole: what is beside it on the line comes after a space.
            words.any(|w| {
                names
                    .iter()
                    .any(|n| w == *n || w.starts_with(&format!("{n} ")))
            })
        };
        let unsaid: Vec<&&str> = open.iter().filter(|what| !is_said(what)).collect();
        if unsaid.is_empty() {
            return;
        }
        // A device already let go takes a moment to close: one more picture, at most.
        let end = Instant::now() + Duration::from_secs(2);
        while unsaid.iter().any(|what| self.open_devices().contains(what)) {
            assert!(
                Instant::now() < end,
                "ouvert sans que rien ne le dise : {unsaid:?}\n{screen}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// With `OVA_SHOTS` set to a folder, write there what the screen looks like,
    /// colours included, to be turned into a picture.
    pub fn shot(&mut self, name: &str) {
        let Some(folder) = std::env::var_os("OVA_SHOTS") else {
            return;
        };
        self.screen();
        let size = self.surface.size();
        let hex = |c: ova_term::Color, default: &str| match c {
            ova_term::Color::Rgb(c) => format!("{:02x}{:02x}{:02x}", c.r, c.g, c.b),
            _ => default.to_string(),
        };
        let mut out = format!("{} {}\n", size.w, size.h);
        for y in 0..size.h {
            for x in 0..size.w {
                let cell = self.surface.cell(x, y).unwrap();
                let style = cell.style();
                let all = [
                    ova_term::Attrs::BOLD,
                    ova_term::Attrs::DIM,
                    ova_term::Attrs::ITALIC,
                    ova_term::Attrs::UNDERLINE,
                    ova_term::Attrs::REVERSE,
                    ova_term::Attrs::STRIKE,
                ];
                let attrs = all.iter().enumerate();
                let attrs: u8 = attrs
                    .map(|(i, a)| u8::from(style.attrs.contains(*a)) << i)
                    .sum();
                let (fg, bg) = (hex(style.fg, "d0d0d0"), hex(style.bg, "000000"));
                out.push_str(&format!("{x}\t{y}\t{fg}\t{bg}\t{attrs}\t{}\n", cell.text()));
            }
        }
        for p in self.surface.images().iter().filter(|p| p.offset.y == 0) {
            let data: String = p.image.data().iter().map(|b| format!("{b:02x}")).collect();
            out.push_str(&format!(
                "I\t{}\t{}\t{}\t{}\t{}\t{}\t{data}\n",
                p.rect.x,
                p.rect.y,
                p.rect.w,
                p.rect.h,
                p.image.width(),
                p.image.height()
            ));
        }
        std::fs::write(Path::new(&folder).join(format!("{name}.cells")), out).unwrap();
    }

    /// What the keyboard is on, as its mark shows; nothing while they write.
    pub fn marked(&mut self) -> String {
        self.screen();
        let mark = ova_term::Color::Rgb(ova_ui::Theme::dark().select);
        let size = self.surface.size();
        let row = |y| -> String {
            let cells = (0..size.w).filter_map(|x| self.surface.cell(x, y));
            let marked = cells.filter(|c| c.style().bg == mark);
            marked.map(|c| c.text().to_string()).collect()
        };
        let rows: Vec<String> = (0..size.h).map(row).filter(|r| !r.is_empty()).collect();
        rows.join("\n")
    }

    /// Whether what they type goes in a text.
    pub fn is_writing(&mut self) -> bool {
        self.screen();
        self.surface.cursor().is_some()
    }

    /// One line of the screen, from the top or, if negative, from the bottom.
    pub fn line(&mut self, y: i32) -> String {
        self.screen();
        let h = i32::from(self.surface.size().h);
        self.surface.row_text(y.rem_euclid(h) as u16)
    }

    pub fn pictures(&self) -> usize {
        self.surface.images().len()
    }

    /// The colours of the left and right halves of each picture on the screen.
    pub fn films(&self) -> Vec<(Rgb, Rgb)> {
        let sides = |p: &Placement| {
            let (w, h) = (p.image.width(), p.image.height());
            let at = |x| p.image.pixel(x, h / 2);
            (at(w / 4), at(w * 3 / 4))
        };
        self.surface.images().iter().map(sides).collect()
    }

    /// Where the largest picture on the screen is.
    pub fn largest_picture(&self) -> Rect {
        let all = self.surface.images().iter().map(|p| p.rect);
        all.max_by_key(|r| u32::from(r.w) * u32::from(r.h))
            .expect("a picture")
    }

    /// Wait for the screen to be as wanted.
    pub async fn until(&mut self, what: &str, wanted: impl Fn(&str) -> bool) {
        let end = Instant::now() + SOON;
        loop {
            let screen = self.screen();
            if wanted(&screen) {
                return;
            }
            assert!(
                Instant::now() < end,
                "attendu : {what}\n{}\n{screen}\n{}",
                "─".repeat(80),
                "─".repeat(80)
            );
            let wait = self.app.next_tick().min(Duration::from_millis(100));
            match timeout(wait, self.events.recv()).await {
                Ok(Some(event)) => self.app.on_event(event),
                Ok(None) => panic!("no more news"),
                Err(_) => self.app.on_tick(),
            }
            while let Ok(event) = self.events.try_recv() {
                self.app.on_event(event);
            }
        }
    }

    /// Take in what has arrived, without waiting for more.
    pub fn take_in(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.app.on_event(event);
        }
        self.app.on_tick();
        self.screen();
    }

    /// Wait until the server has answered everything.
    pub async fn calm(&mut self) {
        let end = Instant::now() + SOON;
        while self.app.is_waiting() {
            assert!(Instant::now() < end, "still waiting");
            self.wait(5).await;
        }
        self.screen();
    }

    pub async fn see(&mut self, text: &str) {
        self.until(text, |screen| screen.contains(text)).await;
    }

    /// Wait for this many unread messages to be counted in the first column.
    pub async fn unread(&mut self, count: u32) {
        let w = self.surface.size().w;
        let column = if w < 64 { w } else { (w / 4).clamp(22, 32) };
        let of = |line: &str| -> u32 {
            let line: String = line.chars().take(column.into()).collect();
            let last = line.trim_end().rsplit(' ').next();
            last.and_then(|n| n.parse().ok()).unwrap_or(0)
        };
        self.until(&format!("{count} non lus"), |screen| {
            screen.lines().map(of).sum::<u32>() == count
        })
        .await;
    }

    pub async fn not_see(&mut self, text: &str) {
        let what = format!("plus de « {text} »");
        self.until(&what, |screen| !screen.contains(text)).await;
    }

    /// Look for something in the palette, and do it.
    pub fn go(&mut self, query: &str) {
        self.press("ctrl+k");
        self.write(query);
        self.press("enter");
    }

    /// Let what is under way arrive, for a moment.
    pub async fn wait(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            match timeout(Duration::from_millis(20), self.events.recv()).await {
                Ok(Some(event)) => self.app.on_event(event),
                _ => self.app.on_tick(),
            }
        }
        self.screen();
    }

    /// The same, but nothing of it is on the screen yet.
    pub async fn blink(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            if let Ok(Some(event)) = timeout(Duration::from_millis(20), self.events.recv()).await {
                self.app.on_event(event);
            }
        }
    }

    /// Wait for news of their only server that nothing on the screen tells.
    pub async fn learns(&mut self, wanted: impl Fn(&Guild) -> bool) {
        let end = Instant::now() + SOON;
        while !self.app.known().guilds.first().is_some_and(&wanted) {
            assert!(Instant::now() < end, "{}", self.screen());
            self.wait(10).await;
        }
    }

    /// Wait until they may do something there.
    pub async fn may(&mut self, what: Permissions) {
        let allows = |g: &Guild| g.details.as_ref().map(|d| d.permissions.allows(what));
        self.learns(|g| allows(g) == Some(true)).await;
    }

    pub fn files(&self) -> Paths {
        Paths::within(&self.dir)
    }

    /// Wait for what is kept from one time to the next.
    pub async fn remembers(&mut self, wanted: impl Fn(&State) -> bool) {
        let path = self.files().state;
        let end = Instant::now() + SOON;
        while !State::load(&path).is_ok_and(|s| wanted(&s)) {
            assert!(Instant::now() < end, "{:?}", State::load(&path));
            self.wait(50).await;
        }
    }
}

/// A picture file.
pub fn write_png(path: &Path, w: u32, h: u32) {
    let image = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, 128])
    });
    image.save(path).unwrap();
}
