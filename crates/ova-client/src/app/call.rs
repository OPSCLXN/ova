//! The call the user is in.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use ova_proto::{CallEnd, ClientMsg, MessageTarget, ServerMsg, UserId, VideoSource};

use super::command::{Command, FormKind, Items, MenuItem};
use super::stage::Stage;
use super::{App, Effect, Focus};
use crate::config::Notifications;
use crate::live::{Chime, Film, Live, Outlet, Ringer};

/// How long a call cut off by the network is resumed when it comes back.
const RESUME: Duration = Duration::from_secs(120);

/// How long a call rings.
const RING: Duration = Duration::from_secs(40);

/// With more people than that, they come and go without a sound.
const CROWD: usize = 12;

/// The call the user is in, on this device.
#[derive(Debug)]
pub struct Call {
    /// Where it takes place.
    pub target: MessageTarget,
    /// Since when.
    pub since: Instant,
    /// Whether the user's microphone is cut.
    pub muted: bool,
    /// Whether the user hears nothing.
    pub deafened: bool,
    /// What the user shows: their camera, a screen.
    pub films: Vec<Film>,
    /// Since when it is cut off by the network, if it is.
    pub paused: Option<Instant>,
    /// Who can be heard speaking, the user included.
    pub speaking: BTreeSet<UserId>,
    /// The microphone and the speakers, at work as long as this is there.
    pub live: Live,
}

impl Call {
    /// The user's camera or screen, if they show it.
    pub fn film(&self, source: VideoSource) -> Option<&Film> {
        self.films.iter().find(|f| f.source == source)
    }
}

/// Someone is calling.
#[derive(Debug, Clone, Copy)]
pub struct Ringing {
    /// Where.
    pub target: MessageTarget,
    /// Who.
    pub user: UserId,
    /// Since when.
    since: Instant,
    /// When the bell last rang.
    rang: Instant,
}

impl App {
    /// Join a call, or leave it if the user is in it.
    pub(super) fn toggle_call(&mut self, target: MessageTarget) {
        let joining = self.joining.is_some_and(|(_, t)| t == target);
        if joining || self.call.as_ref().is_some_and(|c| c.target == target) {
            self.hang_up();
        } else {
            self.join_call(target);
        }
    }

    /// Join the call of a conversation, or start it.
    pub(super) fn join_call(&mut self, target: MessageTarget) {
        self.ringing = self.ringing.filter(|r| r.target != target);
        // Go there, unless the user is in the middle of something.
        if self.current != Some(target) && self.layers.is_empty() {
            self.open(target);
        }
        self.enter_call(target);
    }

    fn enter_call(&mut self, target: MessageTarget) {
        self.last_request += 1;
        let attempt = (self.last_request, target);
        self.joining = Some(attempt);
        self.ask(ClientMsg::JoinVoice { target }, move |app, answer| {
            if app.joining != Some(attempt) {
                return; // given up meanwhile
            }
            app.joining = None;
            match answer {
                Ok(_) => app.joined(target),
                Err(e) if e.lost && app.call.is_some() => {} // at the next connection
                Err(e) => {
                    app.hang_up_locally();
                    app.complain(e.text);
                }
            }
        });
    }

    fn joined(&mut self, target: MessageTarget) {
        let Some(link) = &self.link else { return };
        let remote = link.remote.clone();
        self.model.in_call = Some(target);
        self.ringing = None;
        // Whoever cut their microphone in a call did not mean only that one.
        let was = self.call.as_ref();
        let (muted, deafened) = was.map_or((false, false), |c| (c.muted, c.deafened));
        match self.call.as_mut().filter(|c| c.target == target) {
            // Back after a break of the network: everything is still there.
            Some(call) => {
                call.paused = None;
                call.live.watch_again();
            }
            None => {
                // The one before, if any, must be over first.
                self.call = None;
                let live = self.go_live(Outlet::Call(remote), self.config.audio.clone());
                live.set_muted(muted);
                live.set_deafened(deafened);
                let known = self.state.servers.first();
                for (user, percent) in known.iter().flat_map(|s| &s.volumes) {
                    live.set_volume_of(*user, *percent);
                }
                live.chime(Chime::Arrival);
                self.call = Some(Call {
                    target,
                    since: Instant::now(),
                    muted,
                    deafened,
                    films: Vec::new(),
                    paused: None,
                    speaking: BTreeSet::new(),
                    live,
                });
                self.show_call = self.current == Some(target) && self.is_filmed(target);
            }
        }
        if let Some(call) = &self.call {
            call.live.set_people(&self.people_in(target));
        }
        if muted {
            self.quiet(ClientMsg::SetMute { muted });
        }
        self.announce_films();
    }

    /// Whether anyone in a call can be seen.
    pub(super) fn is_filmed(&self, target: MessageTarget) -> bool {
        let mut people = self.model.calls.get(&target).into_iter().flatten();
        people.any(|p| p.camera || p.screen)
    }

    /// Who is in the call of a conversation.
    fn people_in(&self, target: MessageTarget) -> BTreeSet<UserId> {
        let people = self.model.calls.get(&target);
        people.into_iter().flatten().map(|p| p.user).collect()
    }

    /// Leave the call.
    pub(super) fn hang_up(&mut self) {
        if self.call.is_some() || self.joining.is_some() {
            self.quiet(ClientMsg::LeaveVoice);
            self.hang_up_locally();
        }
    }

    /// Stop everything about the call on this device.
    pub(super) fn hang_up_locally(&mut self) {
        self.joining = None;
        self.close_shares();
        self.call = None;
        self.model.in_call = None;
        if self.stage_is_shown() && self.focus == Focus::Chat {
            self.focus = Focus::Composer;
        }
        self.show_call = false;
        self.stage = Stage::default();
    }

    /// The server says the call is over for this device.
    pub(super) fn call_ended(&mut self, reason: CallEnd) {
        self.hang_up_locally();
        match reason {
            CallEnd::Left => {}
            CallEnd::MovedElsewhere => self.say("L'appel continue sur un autre de vos appareils"),
            CallEnd::Removed => self.complain("Vous n'avez plus accès à cet appel"),
        }
    }

    /// The connection was lost.
    pub(super) fn pause_call(&mut self) {
        if let Some(call) = &mut self.call {
            call.paused.get_or_insert_with(Instant::now);
        }
    }

    /// The connection is back.
    pub(super) fn resume_call(&mut self) {
        let Some(call) = &self.call else { return };
        let recent = call.paused.is_none_or(|p| p.elapsed() < RESUME);
        let target = call.target;
        if recent && self.model.knows(target) {
            self.enter_call(target);
        } else {
            self.hang_up_locally();
        }
    }

    /// Cut or open the microphone.
    pub(super) fn toggle_mute(&mut self) {
        let Some(call) = &mut self.call else {
            self.say("Vous n'êtes dans aucun appel");
            return;
        };
        call.muted = !call.muted;
        // Speaking to people one does not hear makes no sense.
        call.deafened &= call.muted;
        let muted = call.muted;
        call.live.set_muted(muted);
        call.live.set_deafened(call.deafened);
        self.quiet(ClientMsg::SetMute { muted });
    }

    /// Hear nothing any more, and cut the microphone; or the opposite.
    pub(super) fn toggle_deafen(&mut self) {
        let Some(call) = &mut self.call else {
            self.say("Vous n'êtes dans aucun appel");
            return;
        };
        call.deafened = !call.deafened;
        let change = call.muted != call.deafened;
        call.muted = call.deafened;
        let muted = call.muted;
        call.live.set_muted(muted);
        call.live.set_deafened(call.deafened);
        if change {
            self.quiet(ClientMsg::SetMute { muted });
        }
    }

    /// Whether someone can be heard right now.
    pub(super) fn is_speaking(&self, target: MessageTarget, user: UserId) -> bool {
        self.call
            .as_ref()
            .is_some_and(|c| c.target == target && c.paused.is_none() && c.speaking.contains(&user))
    }

    /// What can be done about someone in a call.
    pub(super) fn talker_menu(&self, target: MessageTarget, user: UserId) -> Vec<MenuItem> {
        let mut items = Items(Vec::new());
        let here = self.call.as_ref().is_some_and(|c| c.target == target);
        let me = user == self.model.my_id();
        if here && me {
            let muted = self.call.as_ref().is_some_and(|c| c.muted);
            let label = if muted {
                "Rouvrir mon micro"
            } else {
                "Couper mon micro"
            };
            let act = Command::Act(crate::keymap::Action::ToggleMute);
            items.add(true, 'c', label, act);
            self.film_items(&mut items);
            items.add(true, 's', "Réglages du son", Command::Sound);
        }
        let volume = format!("Volume ({} %)", self.volume_of(user));
        let form = Command::Form(FormKind::Volume(user));
        items.add(here && !me, 'v', volume, form);
        items
            .0
            .extend(self.member_menu(user, self.model.server_of(target)));
        items.0
    }

    /// Someone is calling.
    pub(super) fn ring(&mut self, target: MessageTarget, user: UserId) {
        if self.call.is_some() {
            let name = self.model.name_of(user, None);
            self.say(format!("{name} vous appelle"));
            return;
        }
        let now = Instant::now();
        self.ringing = Some(Ringing {
            target,
            user,
            since: now,
            rang: now,
        });
        let name = self.model.name_of(user, None);
        self.notify("Ova", &format!("{name} vous appelle"));
        if self.config.notifications != Notifications::Aucune {
            let audio = &self.config.audio;
            let ringer = Ringer::start(self.sound.clone(), audio.output.clone(), audio.volume);
            self.ringer = Some(ringer);
        }
    }

    /// Ring again, or stop.
    pub(super) fn tick_ringing(&mut self) {
        let Some(ringing) = &mut self.ringing else {
            return;
        };
        let alone = !self.model.calls.contains_key(&ringing.target);
        if alone || ringing.since.elapsed() > RING {
            let (user, answered) = (ringing.user, !alone);
            self.ringing = None;
            if !answered {
                let name = self.model.name_of(user, None);
                self.say(format!("Appel manqué de {name}"));
            }
        } else if ringing.rang.elapsed() > Duration::from_secs(3) {
            ringing.rang = Instant::now();
            // Without speakers, there is still the terminal's bell.
            if self.ringer.as_ref().is_some_and(|r| !r.is_heard()) {
                self.effects.push(Effect::Bell);
            }
        }
    }

    /// The call of the current conversation, or the one the user is in.
    pub(super) fn call_command(&self) -> Option<Command> {
        let target = match (&self.ringing, &self.call) {
            (Some(r), _) => r.target,
            (_, Some(c)) => c.target,
            _ => self.current?,
        };
        Some(Command::Call(target))
    }

    /// Take in what concerns calls.
    pub(super) fn call_event(&mut self, msg: &ServerMsg) {
        let Some(call) = &self.call else { return };
        match msg {
            ServerMsg::VoiceLeft { target, reason }
                if target.is_none_or(|target| target == call.target) =>
            {
                self.call_ended(*reason);
            }
            ServerMsg::VoiceState {
                target,
                participants,
            } if *target == call.target => {
                let me = self.model.my_id();
                let before = self.model.calls.get(target).cloned().unwrap_or_default();
                self.films_changed(&before, participants);
                let Some(call) = &self.call else { return };
                let before: BTreeSet<UserId> = before.iter().map(|p| p.user).collect();
                let now: BTreeSet<UserId> = participants.iter().map(|p| p.user).collect();
                call.live.set_people(&now);
                let changed = |a: &BTreeSet<UserId>, b| a.difference(b).any(|p| *p != me);
                if now.len() > CROWD || call.paused.is_some() {
                } else if changed(&now, &before) {
                    call.live.chime(Chime::Arrival);
                } else if changed(&before, &now) {
                    call.live.chime(Chime::Departure);
                }
            }
            ServerMsg::KeyframeNeeded { source } => {
                if let Some(film) = call.film(*source) {
                    film.want_key();
                }
            }
            ServerMsg::ResendNeeded { source, packets } => {
                if let Some(film) = call.film(*source) {
                    film.resend(packets);
                }
            }
            _ => {}
        }
    }
}
