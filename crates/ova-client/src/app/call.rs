//! The call the user is in.

use std::time::{Duration, Instant};

use ova_proto::{CallEnd, ClientMsg, MessageTarget, ServerMsg, UserId, VideoSource};

use super::command::{Command, MenuItem};
use super::{App, Effect};

/// How long a call cut off by the network is resumed when it comes back.
const RESUME: Duration = Duration::from_secs(120);

/// How long a call rings.
const RING: Duration = Duration::from_secs(40);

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
    /// Whether the user's camera is shared.
    pub camera: bool,
    /// Whether the user's screen is shared.
    pub screen: bool,
    /// Since when it is cut off by the network, if it is.
    pub paused: Option<Instant>,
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
        if self.call.as_ref().is_some_and(|c| c.target == target) {
            self.hang_up();
        } else {
            self.join_call(target);
        }
    }

    /// Join the call of a conversation, or start it.
    pub(super) fn join_call(&mut self, target: MessageTarget) {
        self.ringing = self.ringing.filter(|r| r.target != target);
        self.ask(
            ClientMsg::JoinVoice { target },
            move |app, answer| match answer {
                Ok(_) => app.joined(target),
                Err(e) => {
                    app.hang_up_locally();
                    app.complain(e.text);
                }
            },
        );
    }

    fn joined(&mut self, target: MessageTarget) {
        self.model.in_call = Some(target);
        let before = self.call.take().filter(|c| c.target == target);
        let (muted, deafened) = before
            .as_ref()
            .map_or((false, false), |c| (c.muted, c.deafened));
        self.call = Some(Call {
            target,
            since: before.map_or_else(Instant::now, |c| c.since),
            muted,
            deafened,
            camera: false,
            screen: false,
            paused: None,
        });
        if muted {
            self.quiet(ClientMsg::SetMute { muted });
        }
        self.show_call = true;
    }

    /// Leave the call.
    pub(super) fn hang_up(&mut self) {
        if self.call.is_some() {
            self.quiet(ClientMsg::LeaveVoice);
            self.hang_up_locally();
        }
    }

    /// Stop everything about the call on this device.
    pub(super) fn hang_up_locally(&mut self) {
        self.call = None;
        self.model.in_call = None;
        self.show_call = false;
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
            self.join_call(target);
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
        if change {
            self.quiet(ClientMsg::SetMute { muted });
        }
    }

    /// Share the camera or the screen, or stop.
    pub(super) fn toggle_video(&mut self, source: VideoSource) {
        let _ = source;
        if self.call.is_none() {
            self.say("Vous n'êtes dans aucun appel");
        }
    }

    /// Whether someone can be heard right now.
    pub(super) fn is_speaking(&self, target: MessageTarget, user: UserId) -> bool {
        let _ = (target, user);
        false
    }

    /// What can be done about someone in a call.
    pub(super) fn talker_menu(&self, target: MessageTarget, user: UserId) -> Vec<MenuItem> {
        self.member_menu(user, self.model.server_of(target))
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
        self.effects.push(Effect::Bell);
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
            self.effects.push(Effect::Bell);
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
        if let ServerMsg::VoiceLeft { target, reason } = msg {
            let mine = self.call.as_ref().map(|c| c.target);
            if mine.is_some() && (target.is_none() || *target == mine) {
                self.call_ended(*reason);
            }
        }
    }
}
