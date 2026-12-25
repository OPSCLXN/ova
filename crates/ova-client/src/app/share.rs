//! Showing one's camera, or a screen, in a call.
//!
//! First to oneself: a dialog shows exactly what the others would get, so that
//! nobody finds out too late what is behind them or open on their screen. Nothing
//! leaves the computer before Enter, and a single key stops it.

use ova_media::sight::SYSTEM_ASKS;
use ova_media::Device;
use ova_proto::{ClientMsg, Permissions, UserId, VideoSource, VoiceParticipant};
use ova_term::{Key, KeyCode, Rect, Size, Surface};
use ova_ui::{centered, Line, Pane};

use super::command::{Command, Items, MenuItem};
use super::dialog::Dialog;
use super::{sentence, App, AppEvent};
use crate::config::Quality;
use crate::keymap::Action;
use crate::live::{figures, Film};

/// About to share a camera or a screen.
#[derive(Debug)]
pub struct Share {
    source: VideoSource,
    /// The request for the list below.
    request: u64,
    /// What there is to choose from, once the system said.
    devices: Option<Vec<Device>>,
    chosen: usize,
    /// The one chosen, at work: only the user sees it.
    film: Option<Film>,
    /// Why there is nothing to see.
    trouble: Option<String>,
}

/// How the user calls what they show.
struct Words {
    /// To begin a sentence with.
    yours: &'static str,
    title: &'static str,
    device: &'static str,
    none: &'static str,
    /// When it stops, once shared.
    stopped: &'static str,
    /// What someone else does with theirs.
    shares: &'static str,
}

const fn words(source: VideoSource) -> Words {
    match source {
        VideoSource::Camera => Words {
            yours: "Votre caméra",
            title: "Montrer votre caméra",
            device: "Caméra ",
            none: "Aucune caméra trouvée.",
            stopped: "Votre caméra n'est plus partagée",
            shares: "montre sa caméra",
        },
        VideoSource::Screen => Words {
            yours: "Votre écran",
            title: "Montrer votre écran",
            device: "Écran  ",
            none: "Aucun écran ne peut être montré ici.",
            stopped: "Votre écran n'est plus partagé",
            shares: "montre son écran",
        },
    }
}

const QUALITIES: [Quality; 3] = [Quality::Econome, Quality::Normale, Quality::Haute];

/// What a quality means.
fn describe(source: VideoSource, quality: Quality) -> String {
    let name = match quality {
        Quality::Econome => "Économe",
        Quality::Normale => "Normale",
        Quality::Haute => "Haute",
    };
    let (wish, kbps) = figures(source, quality);
    let (w, h) = wish.size;
    format!("{name} · {w} × {h} · {kbps} kbit/s")
}

impl Share {
    /// Whether it waits for this film.
    fn is_showing(&self, id: u64) -> bool {
        self.film.as_ref().is_some_and(|f| f.id == id)
    }

    fn device(&self) -> Option<&Device> {
        self.devices.as_ref()?.get(self.chosen)
    }
}

impl App {
    /// Show the camera or a screen to the others, or stop.
    pub(super) fn toggle_video(&mut self, source: VideoSource) {
        let Some(call) = &self.call else {
            self.say("Vous n'êtes dans aucun appel");
            return;
        };
        let target = call.target;
        if call.film(source).is_some() {
            self.stop_film(source);
            self.say(words(source).stopped);
            return;
        }
        // The key that opened the dialog closes it too.
        if self.close_shares() == Some(source) {
            return;
        }
        if !self.may_in(target, Permissions::VIDEO) {
            self.complain("Vous ne pouvez rien montrer dans ce salon");
            return;
        }
        self.push(Dialog::Share(Share {
            source,
            request: 0,
            devices: None,
            chosen: 0,
            film: None,
            trouble: None,
        }));
        self.list_sights();
    }

    /// Close the dialog, if it is open. Returns what it was about.
    pub(super) fn close_shares(&mut self) -> Option<VideoSource> {
        let mut found = None;
        self.layers.retain(|l| match &l.dialog {
            Dialog::Share(share) => {
                found = Some(share.source);
                false
            }
            _ => true,
        });
        found
    }

    /// Whether the user tries their camera or their screen before showing it, or their
    /// microphone if `None`: nobody else sees or hears it.
    #[must_use]
    pub fn is_trying(&self, film: Option<VideoSource>) -> bool {
        let Some(source) = film else {
            return self.trial.is_some();
        };
        let mut open = self.layers.iter().map(|l| &l.dialog);
        open.any(|d| matches!(d, Dialog::Share(share) if share.source == source))
    }

    fn open_share(&mut self) -> Option<&mut Share> {
        self.layers.iter_mut().find_map(|l| match &mut l.dialog {
            Dialog::Share(share) => Some(share),
            _ => None,
        })
    }

    /// Ask the system what cameras or screens there are.
    fn list_sights(&mut self) {
        self.last_request += 1;
        let request = self.last_request;
        let (sight, events) = (self.sight.clone(), self.events.clone());
        let Some(share) = self.open_share() else {
            return;
        };
        share.request = request;
        share.trouble = None;
        let source = share.source;
        tokio::task::spawn_blocking(move || {
            let found = match source {
                VideoSource::Camera => sight.cameras(),
                VideoSource::Screen => sight.screens(),
            };
            let found = found.map_err(|e| e.to_string());
            let _ = events.blocking_send(AppEvent::Sights(request, found));
        });
    }

    pub(super) fn sights_listed(&mut self, request: u64, found: Result<Vec<Device>, String>) {
        let usual = self.config.video.camera.clone();
        let Some(share) = self.open_share().filter(|s| s.request == request) else {
            return;
        };
        match found {
            Ok(devices) => {
                let last = devices.iter().position(|d| d.id == usual);
                share.chosen = match share.source {
                    VideoSource::Camera => last.unwrap_or(0),
                    VideoSource::Screen => 0,
                };
                share.devices = Some(devices);
            }
            Err(why) => {
                share.devices = Some(Vec::new());
                share.trouble = Some(sentence(&why));
            }
        }
        self.film_chosen();
    }

    /// Film with what is chosen in the dialog.
    fn film_chosen(&mut self) {
        self.last_request += 1;
        let (id, sight) = (self.last_request, self.sight.clone());
        let (video, events) = (self.config.video.clone(), self.events.clone());
        let Some(share) = self.open_share() else {
            return;
        };
        // The one before must be let go first: it may be the same.
        share.film = None;
        let Some(device) = share.device().map(|d| d.id.clone()) else {
            return;
        };
        share.trouble = None;
        share.film = Some(Film::start(id, share.source, device, &video, sight, events));
    }

    pub(super) fn share_key(&mut self, share: &mut Share, key: Key) -> bool {
        let count = share.devices.as_ref().map_or(0, Vec::len);
        let video = &self.config.video;
        let quality = QUALITIES.iter().position(|q| *q == video.quality);
        let quality = quality.unwrap_or(1);
        match key.code {
            KeyCode::Esc => return false,
            KeyCode::Left | KeyCode::Right if count > 1 => {
                let step = if key.code == KeyCode::Left {
                    count - 1
                } else {
                    1
                };
                share.chosen = (share.chosen + step) % count;
                self.after_key.push(Box::new(App::film_chosen));
            }
            KeyCode::Up => self.set_quality(QUALITIES[(quality + 1).min(2)], Some(share)),
            KeyCode::Down => self.set_quality(QUALITIES[quality.saturating_sub(1)], Some(share)),
            KeyCode::Char('m') if share.source == VideoSource::Camera => {
                let mut config = self.config.clone();
                config.video.mirror = !config.video.mirror;
                if let Some(film) = &share.film {
                    film.set_mirrored(config.video.mirror);
                }
                self.keep_video_settings(config);
            }
            KeyCode::Char('r') => self.after_key.push(Box::new(App::list_sights)),
            KeyCode::Enter => {
                // What was not seen is not shared.
                let seen = |f: &mut Film| f.view().age().is_some();
                if let Some(film) = share.film.take_if(seen) {
                    if let (VideoSource::Camera, Some(d)) = (share.source, share.device()) {
                        let mut config = self.config.clone();
                        config.video.camera.clone_from(&d.id);
                        self.keep_video_settings(config);
                    }
                    self.show_film(film);
                    return false;
                }
            }
            _ => {}
        }
        true
    }

    fn keep_video_settings(&mut self, config: crate::Config) {
        if config != self.config {
            if let Err(e) = self.set_config(config) {
                self.complain(e);
            }
        }
    }

    /// How good what the user shows looks, from now on.
    fn set_quality(&mut self, quality: Quality, share: Option<&Share>) {
        let shown = self.call.iter().flat_map(|c| &c.films);
        for film in shown.chain(share.and_then(|s| s.film.as_ref())) {
            film.set_quality(quality);
        }
        let mut config = self.config.clone();
        config.video.quality = quality;
        self.keep_video_settings(config);
    }

    pub(super) fn choose_quality(&mut self, quality: Quality) {
        self.set_quality(quality, None);
        self.say("Qualité changée");
    }

    /// The qualities to choose from, for what the user shows.
    fn quality_menu(&self, source: VideoSource) -> Command {
        let items = QUALITIES.iter().zip(['1', '2', '3']).map(|(q, key)| {
            let now = if *q == self.config.video.quality {
                " ✓"
            } else {
                ""
            };
            MenuItem {
                key,
                label: format!("{}{now}", describe(source, *q)),
                command: Command::Quality(*q),
            }
        });
        Command::Menu("Qualité de l'image".into(), items.collect())
    }

    /// What the user can do of their own films.
    pub(super) fn film_items(&self, items: &mut Items) {
        let Some(call) = &self.call else { return };
        let may = self.may_in(call.target, Permissions::VIDEO);
        let mut shown = None;
        for (source, action, key, show, hide) in [
            (
                VideoSource::Camera,
                Action::ToggleCamera,
                'i',
                "Montrer ma caméra",
                "Arrêter ma caméra",
            ),
            (
                VideoSource::Screen,
                Action::ToggleScreen,
                'd',
                "Montrer mon écran",
                "Arrêter mon écran",
            ),
        ] {
            let on = call.film(source).is_some();
            shown = shown.or(on.then_some(source));
            let label = if on { hide } else { show };
            items.add(on || may, key, label, Command::Act(action));
        }
        if let Some(source) = shown {
            let menu = self.quality_menu(source);
            items.add(true, 'q', "Qualité de l'image", menu);
        }
    }

    /// Show this film to everyone in the call.
    fn show_film(&mut self, film: Film) {
        let Some(call) = &mut self.call else { return };
        let (source, target) = (film.source, call.target);
        call.films.push(film);
        self.show_call |= self.current == Some(target);
        self.announce_film(source);
    }

    /// Tell the server that a film is coming, and let it go once it agrees.
    fn announce_film(&mut self, source: VideoSource) {
        let film = self.call.as_ref().and_then(|c| c.film(source));
        let Some(id) = film.map(|f| f.id) else {
            return;
        };
        let msg = ClientMsg::SetVideo { source, on: true };
        self.ask(msg, move |app, answer| {
            let (Some(call), Some(link)) = (&app.call, &app.link) else {
                return;
            };
            // Stopped meanwhile, or even begun again.
            let Some(film) = call.film(source).filter(|f| f.id == id) else {
                return;
            };
            match answer {
                Ok(_) => {
                    let most = link.info.as_ref().map_or(u32::MAX, |i| i.max_stream_kbps);
                    film.share(link.remote.clone(), most);
                }
                Err(e) if e.lost => {} // at the next connection
                Err(e) => {
                    app.stop_film(source);
                    app.complain(e.text);
                }
            }
        });
    }

    /// Back in the call after a break of the network: everything of the user's that
    /// was seen is announced again.
    pub(super) fn announce_films(&mut self) {
        let films = self.call.iter().flat_map(|c| &c.films);
        let sources: Vec<VideoSource> = films.map(|f| f.source).collect();
        for source in sources {
            self.announce_film(source);
        }
    }

    /// Stop showing the camera or the screen.
    fn stop_film(&mut self, source: VideoSource) {
        if let Some(call) = &mut self.call {
            call.films.retain(|f| f.source != source);
            self.quiet(ClientMsg::SetVideo { source, on: false });
        }
    }

    /// A camera or a screen cannot be filmed, or not any more.
    pub(super) fn film_lost(&mut self, id: u64, why: &str) {
        if let Some(share) = self.open_share().filter(|s| s.is_showing(id)) {
            share.film = None;
            share.trouble = Some(sentence(why));
            return;
        }
        let films = self.call.iter().flat_map(|c| &c.films);
        let source = films.into_iter().find(|f| f.id == id).map(|f| f.source);
        if let Some(source) = source {
            self.stop_film(source);
            let yours = words(source).yours;
            self.complain(format!("{yours} ne se voit plus : {why}"));
        }
    }

    /// The server says who shows what: deal with what changed.
    pub(super) fn films_changed(&mut self, before: &[VoiceParticipant], now: &[VoiceParticipant]) {
        let Some(call) = &self.call else { return };
        let target = call.target;
        let me = self.model.my_id();
        let shown = |people: &[VoiceParticipant], user: UserId, source| {
            let person = people.iter().find(|p| p.user == user);
            person.is_some_and(|p| match source {
                VideoSource::Camera => p.camera,
                VideoSource::Screen => p.screen,
            })
        };
        call.live
            .keep_films(|(user, source)| shown(now, user, source));

        // The server can take away the right to show, or have missed something.
        let films = call.films.iter().filter(|f| f.is_shared());
        let refused = films.map(|f| f.source).find(|s| !shown(now, me, *s));
        if let Some(source) = refused {
            self.announce_film(source);
        }

        if self.stage_is_shown() {
            return;
        }
        let server = self.model.server_of(target);
        let mut news = None;
        for p in now.iter().filter(|p| p.user != me) {
            for source in [VideoSource::Camera, VideoSource::Screen] {
                if shown(now, p.user, source) && !shown(before, p.user, source) {
                    let name = self.model.name_of(p.user, server);
                    news = Some(format!("{name} {}", words(source).shares));
                }
            }
        }
        if let Some(news) = news {
            let key = self.keymap.key_of(Action::ToggleCallView);
            self.say(format!("{news} · {key} : regarder"));
        }
    }

    pub(super) fn draw_share(&self, share: &Share, surface: &mut Surface, area: Rect) {
        let theme = &self.theme;
        let base = theme.on_panel();
        let dim = base.fg(theme.dim);
        let size = Size::new(area.w.min(84), area.h.min(34));
        let mut pane = Pane::new(surface, centered(area, size));
        let words = words(share.source);
        let mut inside = pane.boxed(words.title, theme.title(), base);
        let (w, h) = (inside.width(), inside.height());

        let none = share.devices.as_ref().is_some_and(Vec::is_empty);
        let count = share.devices.as_ref().map_or(0, Vec::len);
        let seen = share
            .film
            .as_ref()
            .is_some_and(|f| f.view().age().is_some());
        let mut keys = Vec::new();
        if seen {
            keys.push("Entrée : montrer");
        } else if none || share.trouble.is_some() {
            keys.push("r : réessayer");
        }
        if count > 1 {
            keys.push("← → : choisir");
        }
        keys.push("↑ ↓ : qualité");
        if share.source == VideoSource::Camera {
            keys.push("m : miroir");
        }
        keys.push("Échap : annuler");
        let hint = ova_ui::wrap(
            &Line::new().with(keys.join(" · "), dim),
            w.saturating_sub(2),
        );

        // Under the picture: which device, how good, who sees it, a blank, the keys.
        let facts = 4 + hint.len() as u16;
        let room = Size::new(w, h.saturating_sub(facts));
        let mut screen = inside.part(Rect::new(0, 0, room.w, room.h));
        screen.clear(theme.text());
        let mut say = |text: &str, color| {
            let style = theme.text().fg(color);
            let line = Line::new().with(text, style);
            let rows = ova_ui::wrap(&line, room.w.saturating_sub(4));
            let top = (room.h / 2).saturating_sub(rows.len() as u16 / 2);
            for (i, row) in rows.iter().enumerate() {
                screen.text_center(top + i as u16, &row.plain(), style);
            }
        };
        if let Some(why) = &share.trouble {
            say(why, theme.warn);
        } else if none {
            say(words.none, theme.warn);
        } else if seen && !self.terminal.video {
            let text = "Ce terminal ne montre pas la vidéo : les autres la verront.";
            say(text, theme.dim);
        } else if let Some(film) = share.film.as_ref().filter(|_| seen) {
            let films = self.stage.tiles() + 1;
            self.draw_film(&mut screen, room, film.view(), films);
        } else if share.device().is_some_and(|d| d.id == SYSTEM_ASKS) {
            let text = "Choisissez ce que vous montrez dans la fenêtre que votre bureau ouvre.";
            say(text, theme.fg);
        } else if share.devices.is_some() {
            say("L'image arrive…", theme.dim);
        } else {
            say("Un instant…", theme.dim);
        }

        let y = room.h;
        let device = share.device().map_or("—", |d| d.name.as_str());
        let x = inside.text(1, y, words.device, dim);
        let place = if count > 1 {
            format!("‹ {device} › {}/{count}", share.chosen + 1)
        } else {
            device.to_string()
        };
        inside.short(x + 1, y, w.saturating_sub(x + 2), &place, base);
        let quality = describe(share.source, self.config.video.quality);
        let x = inside.text(1, y + 1, "Qualité", dim);
        inside.short(x + 1, y + 1, w.saturating_sub(x + 2), &quality, base);
        if seen {
            let only = "Pour l'instant, cette image reste sur votre ordinateur.";
            inside.short(1, y + 2, w, only, base.fg(theme.ok));
        }

        for (i, row) in hint.iter().enumerate() {
            inside.line(1, y + 4 + i as u16, row);
        }
    }
}
