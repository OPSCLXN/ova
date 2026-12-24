//! Choosing and trying out microphone and speakers.

use ova_media::sound::{Device, Devices};
use ova_proto::UserId;
use ova_term::Style;
use ova_ui::{Form, Line, Theme};

use super::command::FormKind;
use super::dialog::Dialog;
use super::{App, AppEvent};
use crate::config::Audio;
use crate::live::{Live, LiveEvent, Outlet};

/// The loudest a voice can be turned up to, in percent.
const LOUDEST: u16 = 200;

/// The user listens to themselves.
#[derive(Debug)]
pub struct Trial {
    /// Their microphone and speakers, at work.
    pub live: Live,
    /// Whether the voice goes through right now.
    speaking: bool,
}

/// The devices to choose from: what each is called, and what it says. The one in
/// use stays there even unplugged.
fn choices<'a>(devices: &'a [Device], chosen: &'a str) -> Vec<(&'a str, String)> {
    let mut all = vec![("", "celui du système".to_string())];
    all.extend(devices.iter().map(|d| (d.id.as_str(), d.name.clone())));
    if !all.iter().any(|(id, _)| *id == chosen) {
        all.push((chosen, format!("{chosen} (absent)")));
    }
    all
}

/// Loudnesses to choose from, in percent.
fn percents(chosen: u16) -> Vec<u16> {
    let mut all: Vec<u16> = (0..=LOUDEST).step_by(10).collect();
    if let Err(place) = all.binary_search(&chosen) {
        all.insert(place, chosen);
    }
    all
}

fn volume(form: Form, name: &'static str, label: &str, chosen: u16) -> Form {
    let all = percents(chosen);
    let at = all.iter().position(|p| *p == chosen).unwrap_or(0);
    form.choice(name, label, all.iter().map(|p| format!("{p} %")), at)
}

/// The settings of sound, as a form says them.
fn read(form: &Form, devices: &Devices, before: &Audio) -> Audio {
    let device = |name, list: &[Device], chosen| {
        let all = choices(list, chosen);
        all.get(form.selected(name))
            .map_or_else(String::new, |(id, _)| (*id).into())
    };
    let percent = |name, chosen| {
        let all = percents(chosen);
        all.get(form.selected(name)).copied().unwrap_or(chosen)
    };
    Audio {
        input: device("micro", &devices.inputs, &before.input),
        output: device("sortie", &devices.outputs, &before.output),
        volume: percent("volume", before.volume),
        gain: percent("gain", before.gain),
        gate: form.is_on("silences"),
        echo: form.is_on("echo"),
        noise: form.is_on("bruits"),
        level: form.is_on("niveau"),
    }
}

/// How loud the microphone is, as a row of marks.
fn meter(level: f32, speaking: bool, theme: &Theme) -> Line {
    const MARKS: usize = 24;
    let base = theme.on_panel();
    let lit = (level.clamp(0.0, 1.0) * MARKS as f32).round() as usize;
    let color = if speaking { theme.ok } else { theme.warn };
    Line::new()
        .with("  Votre micro ", base)
        .with("▮".repeat(lit), base.fg(color))
        .with("▯".repeat(MARKS - lit), base.fg(theme.dim))
}

impl App {
    /// See what devices there are, then show the settings of sound.
    pub(super) fn open_sound(&mut self) {
        let (sound, events) = (self.sound.clone(), self.events.clone());
        self.last_request += 1;
        self.listing_devices = self.last_request;
        let request = self.last_request;
        tokio::task::spawn_blocking(move || {
            let devices = sound.devices().map_err(|e| e.to_string());
            let _ = events.blocking_send(AppEvent::Devices(request, devices));
        });
    }

    pub(super) fn devices_listed(&mut self, request: u64, found: Result<Devices, String>) {
        if request != self.listing_devices {
            return;
        }
        let (devices, error) = match found {
            Ok(devices) => (devices, None),
            Err(why) => (Devices::default(), Some(super::sentence(&why))),
        };
        self.open_form(FormKind::Sound(Box::new(devices)));
        if let Some(Dialog::Form(_, form)) = self.layers.last_mut().map(|l| &mut l.dialog) {
            form.error = error;
        }
        if let Some(call) = &self.call {
            call.live.set_metering(true);
        }
    }

    pub(super) fn sound_form(&self, devices: &Devices) -> Form {
        let a = &self.config.audio;
        let of = |list: &[Device], chosen: &str| {
            let all = choices(list, chosen);
            let at = all.iter().position(|(id, _)| *id == chosen).unwrap_or(0);
            let names: Vec<String> = all.into_iter().map(|(_, name)| name).collect();
            (names, at)
        };
        let (inputs, input) = of(&devices.inputs, &a.input);
        let (outputs, output) = of(&devices.outputs, &a.output);
        let mut form = Form::new("Son").choice("micro", "Micro", inputs, input);
        form = volume(form, "gain", "Volume de votre micro", a.gain);
        form = form.choice("sortie", "Écouter avec", outputs, output);
        form = volume(form, "volume", "Volume des autres", a.volume);
        form = form
            .toggle("echo", "Effacer l'écho de vos haut-parleurs", a.echo)
            .toggle("bruits", "Effacer les bruits autour de vous", a.noise)
            .toggle("niveau", "Garder votre voix à un niveau égal", a.level)
            .toggle("silences", "Ne rien envoyer pendant vos silences", a.gate)
            .live_note("mesure", self.sound_note(0.0, false))
            .button("Enregistrer");
        if self.call.is_none() {
            form = form.button("Essayer le micro");
        }
        form
    }

    /// What is said of the microphone under its settings.
    fn sound_note(&self, level: f32, speaking: bool) -> Vec<Line> {
        let dim: Style = self.theme.on_panel().fg(self.theme.dim);
        let say = |text: &str| Line::new().with(format!("  {text}"), dim);
        if self.call.is_some() {
            return vec![
                meter(level, speaking, &self.theme),
                say("Vous êtes en appel : les changements s'entendent tout de suite."),
            ];
        }
        if self.trial.is_none() {
            return vec![say(
                "« Essayer le micro » : vous entendre comme les autres.",
            )];
        }
        vec![
            meter(level, speaking, &self.theme),
            say("Parlez : vous vous entendez une seconde plus tard. Rien n'est envoyé."),
        ]
    }

    /// Begin listening to oneself, or stop.
    pub(super) fn toggle_trial(&mut self, form: &mut Form, devices: &Devices) {
        if self.trial.take().is_none() {
            let audio = read(form, devices, &self.config.audio);
            let live = self.go_live(Outlet::Myself, audio);
            live.set_metering(true);
            self.trial = Some(Trial {
                live,
                speaking: false,
            });
        }
        let label = if self.trial.is_some() {
            "Arrêter l'essai"
        } else {
            "Essayer le micro"
        };
        form.set_button(1, label);
        form.set_note("mesure", &self.sound_note(0.0, false));
    }

    /// Open the microphone and the speakers.
    pub(super) fn go_live(&mut self, outlet: Outlet, audio: Audio) -> Live {
        self.last_request += 1;
        Live::start(
            self.last_request,
            self.model.my_id(),
            outlet,
            self.sound.clone(),
            audio,
            self.events.clone(),
        )
    }

    /// Settings of sound are being changed: let the user hear it.
    pub(super) fn sound_changed(&self, form: &Form, devices: &Devices) {
        let audio = read(form, devices, &self.config.audio);
        let trial = self.trial.as_ref().map(|t| &t.live);
        if let Some(live) = trial.or(self.call.as_ref().map(|c| &c.live)) {
            live.set_audio(audio);
        }
    }

    /// Returns whether to keep the form.
    pub(super) fn save_sound(&mut self, form: &mut Form, devices: &Devices) -> bool {
        let mut config = self.config.clone();
        config.audio = read(form, devices, &config.audio);
        if let Err(e) = self.set_config(config) {
            form.error = Some(e);
            return true;
        }
        self.say("Réglages du son enregistrés");
        false
    }

    /// The settings of sound may have been closed, by whatever way: nothing of
    /// what they were trying must go on.
    pub(super) fn end_trial(&mut self) {
        let open = |l: &super::Layer| matches!(l.dialog, Dialog::Form(FormKind::Sound(_), _));
        if self.layers.iter().any(open) {
            return;
        }
        self.trial = None;
        if let Some(call) = self.call.as_mut().filter(|c| c.live.is_metering()) {
            call.live.set_metering(false);
            call.live.set_audio(self.config.audio.clone());
        }
    }

    /// Something happened in a call, or in a trial.
    pub(super) fn on_live(&mut self, id: u64, event: LiveEvent) {
        let trial = self.trial.as_mut().filter(|t| t.live.id == id);
        let trying = trial.is_some();
        let speaking = match (trial, &mut self.call) {
            (Some(trial), _) => {
                if let LiveEvent::Speaking(people) = &event {
                    trial.speaking = !people.is_empty();
                }
                trial.speaking
            }
            (None, Some(call)) if call.live.id == id => {
                if let LiveEvent::Speaking(people) = &event {
                    call.speaking.clone_from(people);
                }
                call.speaking.contains(&self.model.my_id())
            }
            _ => return, // it is over
        };
        match event {
            LiveEvent::Speaking(_) => {}
            LiveEvent::Level(level) => {
                let note = self.sound_note(level, speaking);
                for layer in &mut self.layers {
                    if let Dialog::Form(FormKind::Sound(_), form) = &mut layer.dialog {
                        form.set_note("mesure", &note);
                    }
                }
            }
            LiveEvent::Notice { text, bad: true } => self.complain(text),
            LiveEvent::Notice { text, bad: false } => self.say(text),
            LiveEvent::Unheard if !trying => {
                let key = self.keymap.key_of(crate::keymap::Action::ToggleMute);
                self.say(format!(
                    "Vous parlez, mais votre micro est coupé · {key} : le rouvrir"
                ));
            }
            LiveEvent::Unheard => {}
        }
    }

    // --- How loud someone is -----------------------------------------------

    /// How loud someone is to be, in percent.
    pub(super) fn volume_of(&self, user: UserId) -> u16 {
        let known = self.state.servers.first();
        known
            .and_then(|s| s.volumes.get(&user).copied())
            .unwrap_or(100)
    }

    pub(super) fn volume_form(&self, user: UserId) -> Form {
        let title = format!("Volume de {}", self.model.name_of(user, None));
        volume(
            Form::new(title),
            "volume",
            "Volume, pour vous seulement",
            self.volume_of(user),
        )
        .button("Garder")
    }

    /// The loudness being chosen: let the user hear it.
    pub(super) fn volume_changed(&self, user: UserId, form: &Form) {
        let all = percents(self.volume_of(user));
        if let (Some(call), Some(percent)) = (&self.call, all.get(form.selected("volume"))) {
            call.live.set_volume_of(user, *percent);
        }
    }

    pub(super) fn save_volume(&mut self, user: UserId, form: &Form) {
        let all = percents(self.volume_of(user));
        let percent = all.get(form.selected("volume")).copied().unwrap_or(100);
        if let Some(known) = self.state.servers.first_mut() {
            known.volumes.remove(&user);
            if percent != 100 {
                known.volumes.insert(user, percent);
            }
            self.save_state();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_in_use_can_be_chosen_even_unplugged() {
        let usb = Device {
            id: "usb".into(),
            name: "Casque".into(),
        };
        let ids = |chosen| -> Vec<String> {
            let all = choices(std::slice::from_ref(&usb), chosen);
            all.iter().map(|(id, _)| (*id).to_string()).collect()
        };
        assert_eq!(ids(""), ["", "usb"]);
        assert_eq!(ids("usb"), ["", "usb"]);
        assert_eq!(ids("autre"), ["", "usb", "autre"]);
    }

    #[test]
    fn loudness_written_by_hand_is_offered_too() {
        assert_eq!(percents(100).len(), 21);
        let all = percents(85);
        assert_eq!(all.len(), 22);
        assert!(all.is_sorted() && all.contains(&85));
        assert_eq!(percents(350).last(), Some(&350));
    }
}
