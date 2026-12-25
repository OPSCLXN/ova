//! New versions of Ova: looked for when it opens, installed when the user wants to.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ova_net::update::{file_name, replaceable, Release, UpdateError, Updates, Version};
use ova_term::{Key, KeyCode, Modifiers};

use super::command::{Command, Question};
use super::{App, AppEvent, Effect, Pace};

/// How often to look while Ova stays open.
const EVERY: Duration = Duration::from_secs(24 * 3600);
/// How soon to look again after a failure: a computer that wakes up has no network yet.
/// Then twice as long each time, up to [`AN_HOUR`].
const AGAIN: Duration = Duration::from_secs(60);
const AN_HOUR: Duration = Duration::from_secs(3600);
/// How long the keyboard must have been left alone for a question to come by itself.
const STILL: Duration = Duration::from_secs(1);
/// How long a word about a new version stays.
const A_WHILE: Duration = Duration::from_secs(12);

/// Where new versions come from, and what they replace.
#[derive(Clone, Debug)]
pub struct Renewal {
    /// Where they are published.
    pub updates: Arc<Updates>,
    /// The file of this program.
    pub program: PathBuf,
}

/// Why new versions are looked for, the best reason last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Why {
    /// It has been a while: only a new one is worth a word.
    Daily,
    /// Ova just opened: this is the time to change.
    Opening,
    /// The server cannot be talked to with this one: so is this.
    Needed,
    /// The user wants to know.
    Asked,
}

/// A version newer than this one.
#[derive(Clone, Debug)]
pub struct Found {
    release: Release,
    /// Whether this program can put it in its own place.
    ours: bool,
}

/// Something about new versions.
#[derive(Debug)]
pub enum UpdateEvent {
    /// The last one is newer, or not, or there is no telling.
    Looked(Result<Option<Found>, UpdateError>),
    /// This much of it was received, in percent.
    Receiving(u64, u64),
    /// It took the place of this one, or not.
    Installed(u64, Result<Version, String>),
}

/// How it stands.
#[derive(Debug)]
pub(super) struct Update {
    renewal: Option<Renewal>,
    /// Someone is looking, for this reason.
    looking: Option<Why>,
    /// What was last published is known, since Ova opened.
    known: bool,
    next: Instant,
    /// How long to wait after a failure.
    again: Duration,
    found: Option<Found>,
    /// One is being installed.
    installing: bool,
    /// It is there, and will be the one that runs next time.
    installed: Option<Version>,
    /// The layer of the last question that nobody was waiting for.
    pub unasked: Option<u64>,
}

impl Update {
    pub fn new(renewal: Option<Renewal>) -> Self {
        Self {
            renewal,
            looking: None,
            known: false,
            next: Instant::now(),
            again: AGAIN,
            found: None,
            installing: false,
            installed: None,
            unasked: None,
        }
    }

    /// Someone looked: when to do it again.
    fn looked(&mut self, well: bool) {
        self.known |= well;
        let wait = if well { EVERY } else { self.again };
        self.next = Instant::now() + wait;
        self.again = if well {
            AGAIN
        } else {
            (self.again * 2).min(AN_HOUR)
        };
    }
}

impl App {
    /// How this program stands, for whoever thinks of updating it.
    pub(super) fn version_known(&self) -> String {
        if let Some(installed) = self.update.installed {
            return format!("redémarrer pour avoir la {installed}");
        }
        let newer = self.state.newer.filter(|v| *v > Version::current());
        // Without a place to look, nothing can be done about it here.
        match newer.filter(|_| self.update.renewal.is_some()) {
            Some(newer) => format!("la version {newer} est disponible"),
            None => format!("vous avez la version {}", Version::current()),
        }
    }

    /// Look for a new version if it is time to: each time Ova opens, then once a day.
    pub(super) fn tick_update(&mut self) {
        let update = &self.update;
        let due = update.looking.is_none() && Instant::now() >= update.next;
        // Once one is installed, the next step is to begin again.
        if due && self.config.updates && update.installed.is_none() {
            let why = if update.known {
                Why::Daily
            } else {
                Why::Opening
            };
            self.look_for_update(why);
        }
    }

    /// See what was last published.
    pub(super) fn look_for_update(&mut self, why: Why) {
        let Some(renewal) = self.update.renewal.clone() else {
            if why == Why::Asked {
                self.complain("ce programme ne peut pas se mettre à jour lui-même");
            }
            return;
        };
        if why == Why::Needed && !self.config.updates {
            return;
        }
        if why == Why::Asked {
            self.say("Recherche d'une nouvelle version…");
        }
        // Someone is looking already: the answer will be for both reasons.
        if let Some(already) = self.update.looking {
            self.update.looking = Some(already.max(why));
            return;
        }
        self.update.looking = Some(why);
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let found = renewal.updates.newer().and_then(|newer| {
                let Some(release) = newer else {
                    return Ok(None);
                };
                if !release.has(&file_name("ova")) {
                    return Err(UpdateError::OtherMachine);
                }
                let ours = replaceable(&renewal.program);
                Ok(Some(Found { release, ours }))
            });
            let _ = events.blocking_send(AppEvent::Update(UpdateEvent::Looked(found)));
        });
    }

    /// The user wants the new version, if there is one.
    pub(super) fn update(&mut self) {
        match self.update.installed {
            _ if self.update.installing => self.say("La nouvelle version arrive déjà"),
            Some(version) => self.question(self.restart_question(version)),
            // Whatever was found before, something newer may have come out since.
            None => self.look_for_update(Why::Asked),
        }
    }

    fn update_question(version: Version) -> Question {
        Question {
            title: format!("Mettre Ova à jour vers la version {version} ?"),
            text: format!(
                "Vous avez la version {}. La nouvelle est reçue, vérifiée et essayée avant de \
                 prendre sa place : vous pouvez continuer pendant ce temps.",
                Version::current()
            ),
            yes: "Mettre à jour".into(),
            danger: false,
            then: Command::Install,
        }
    }

    fn restart_question(&self, version: Version) -> Question {
        Question {
            title: format!("Ova {version} est installé"),
            text: match self.would_be_lost() {
                Some(loss) => format!("{loss} Sinon, il servira à la prochaine ouverture."),
                None => "Redémarrer maintenant ? Vous reviendrez où vous en êtes. Sinon, il \
                         servira à la prochaine ouverture."
                    .into(),
            },
            yes: "Redémarrer".into(),
            danger: false,
            then: Command::Restart,
        }
    }

    // --- Questions that nobody was waiting for ----------------------------

    /// Ask something the user did not ask for, if it disturbs nothing; just mention how
    /// things stand otherwise.
    fn ask_by_the_way(&mut self, question: Question) {
        if !self.is_idle() {
            return self.mention_update();
        }
        // It takes the place of the one before, if nobody answered it.
        let before = self.update.unasked.take();
        self.layers.retain(|l| Some(l.id) != before);
        self.question(question);
        self.update.unasked = self.layers.last().map(|l| l.id);
    }

    /// Whether the user is doing nothing that a question would disturb.
    fn is_idle(&self) -> bool {
        let still = self.touched.is_none_or(|at| at.elapsed() >= STILL);
        // Before one is signed in, whatever is open came by itself too.
        let clear = self.is_clear() || !self.signed_in;
        let quiet = self.ringing.is_none() && self.joining.is_none();
        still && clear && quiet && self.would_be_lost().is_none()
    }

    /// Whether nothing is open, but maybe a question that came by itself.
    pub(super) fn is_clear(&self) -> bool {
        let unasked = self.update.unasked;
        self.layers.iter().all(|l| Some(l.id) == unasked)
    }

    /// A question that came by itself must not be in the way: a key that does not answer
    /// it closes it, and does what it would have done without it. Nobody who writes loses
    /// a letter, nor says yes by sending a message.
    pub(super) fn give_way(&mut self, key: Option<Key>) {
        let top = self.layers.last().map(|l| l.id);
        if top.is_none() || top != self.update.unasked {
            return;
        }
        let answers = key.is_some_and(|key| {
            use KeyCode::{Down, Enter, Esc, Left, PageDown, PageUp, Right, Tab, Up};
            let known = matches!(
                key.code,
                Enter | Esc | Tab | Left | Right | Up | Down | PageUp | PageDown
            );
            known && (key.mods.is_empty() || key.mods == Modifiers::SHIFT)
        });
        if !answers {
            self.layers.pop();
            self.dialog_closed();
            self.mention_update();
        }
    }

    /// Say how things stand, without asking anything.
    fn mention_update(&mut self) {
        let text = match (&self.update.installed, &self.update.found) {
            (Some(version), _) => {
                format!("Ova {version} est installé : il servira à la prochaine ouverture")
            }
            (None, Some(found)) => {
                let how = if !found.ours {
                    // Where programs for everyone are, only an administrator writes.
                    if cfg!(windows) {
                        "« ova maj » en administrateur".into()
                    } else {
                        "« sudo ova maj » l'installe".into()
                    }
                } else if self.signed_in {
                    let key = self.keymap.key_of(crate::keymap::Action::Palette);
                    format!("{key} puis « mettre à jour »")
                } else {
                    "« ova maj » l'installe".into()
                };
                format!("Ova {} est disponible · {how}", found.release.version)
            }
            (None, None) => return,
        };
        self.toast(text, false, A_WHILE);
    }

    // --- What happens -----------------------------------------------------

    /// Put the version found in the place of this one.
    pub(super) fn install_update(&mut self) {
        let (Some(renewal), Some(found)) = (&self.update.renewal, &self.update.found) else {
            return;
        };
        let Renewal { updates, program } = renewal.clone();
        let release = found.release.clone();
        if std::mem::replace(&mut self.update.installing, true) {
            return;
        }
        // The last key was the answer: the next question may follow at once.
        self.touched = None;
        let text = format!("Réception d'Ova {}…", release.version);
        let id = self.toast(text, false, AN_HOUR);
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let pace = Pace::new();
            let mut progress = |received: u64, length: Option<u64>| {
                if let Some(length) = length.filter(|_| pace.due()) {
                    let percent = received * 100 / length.max(1);
                    let event = UpdateEvent::Receiving(id, percent);
                    let _ = events.try_send(AppEvent::Update(event));
                }
                // Nobody waits for it any more: the program was quit.
                !events.is_closed()
            };
            let done = updates.install(&release, "ova", &program, &mut progress);
            let done = done.map(|()| release.version).map_err(|e| e.to_string());
            let _ = events.blocking_send(AppEvent::Update(UpdateEvent::Installed(id, done)));
        });
    }

    pub(super) fn on_update(&mut self, event: UpdateEvent) {
        match event {
            UpdateEvent::Looked(found) => {
                let why = self.update.looking.take().unwrap_or(Why::Daily);
                // Nothing for this kind of computer: it was well looked for, and there is
                // nothing to propose.
                let well = matches!(found, Ok(_) | Err(UpdateError::OtherMachine));
                self.update.looked(well);
                match found {
                    Ok(found) => self.looked(why, found),
                    Err(e) => {
                        tracing::info!("nouvelle version : {e}");
                        if why == Why::Asked {
                            self.complain(e.to_string());
                        }
                    }
                }
            }
            UpdateEvent::Receiving(id, percent) => {
                self.progress(
                    id,
                    format!("Réception de la nouvelle version : {percent} %"),
                );
            }
            UpdateEvent::Installed(id, done) => {
                self.update.installing = false;
                self.toasts.retain(|t| t.id != id);
                match done {
                    Ok(version) => {
                        self.update.found = None;
                        self.update.installed = Some(version);
                        self.state.newer = None;
                        self.save_state();
                        self.ask_by_the_way(self.restart_question(version));
                    }
                    Err(e) => self.complain(e),
                }
            }
        }
    }

    fn looked(&mut self, why: Why, found: Option<Found>) {
        let ours = found.as_ref().is_some_and(|f| f.ours);
        let version = found.as_ref().map(|f| f.release.version);
        self.state.newer = version;
        self.save_state();
        self.update.found = found;
        match (version, why) {
            // Nothing can be installed from here: say how to.
            (Some(_), _) if !ours => self.mention_update(),
            (Some(_), Why::Daily) => self.mention_update(),
            (Some(version), Why::Opening | Why::Needed) => {
                self.ask_by_the_way(Self::update_question(version));
            }
            (Some(version), Why::Asked) => self.question(Self::update_question(version)),
            (None, Why::Asked) => self.say(format!(
                "Vous avez la dernière version : {}",
                Version::current()
            )),
            (None, _) => {}
        }
    }

    /// Leave the place to the version just installed.
    pub(super) fn restart(&mut self) {
        if let Some(renewal) = &self.update.renewal {
            self.effects.push(Effect::Restart(renewal.program.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_is_soon_tried_again_then_less_and_less_often() {
        let mut update = Update::new(None);
        assert!(update.next <= Instant::now(), "at once");
        let mut minutes = Vec::new();
        for _ in 0..9 {
            update.looked(false);
            let wait = update.next - Instant::now();
            minutes.push(wait.as_secs().div_ceil(60));
        }
        assert_eq!(minutes, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert!(!update.known);
        update.looked(true);
        assert!(update.known);
        assert!(update.next - Instant::now() > Duration::from_secs(23 * 3600));
        update.looked(false);
        assert!(update.next - Instant::now() <= AGAIN, "from the start");
    }
}
