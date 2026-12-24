//! New versions of Ova: found from time to time, installed when the user wants to.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ova_net::update::{Release, Updates, Version};

use super::command::{Command, Question};
use super::{App, AppEvent, Effect, Pace};

/// How often to look, when the user did not ask.
const EVERY: Duration = Duration::from_secs(24 * 3600);
/// After a failure.
const AGAIN: Duration = Duration::from_secs(3600);

/// Where new versions come from, and what they replace.
#[derive(Clone, Debug)]
pub struct Renewal {
    /// Where they are published.
    pub updates: Arc<Updates>,
    /// The file of this program.
    pub program: PathBuf,
    /// How long to let everything else begin before looking.
    pub after: Duration,
}

/// Why new versions are looked for, the best reason last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Why {
    /// It has been a while: only a new one is worth a word.
    Daily,
    /// The server cannot be talked to with this one: so is this.
    Needed,
    /// The user wants to know.
    Asked,
}

/// Something about new versions.
#[derive(Debug)]
pub enum UpdateEvent {
    /// The last one is newer, or not, or there is no telling.
    Looked(Result<Option<Release>, String>),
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
    /// One is being installed.
    installing: bool,
    next: Instant,
    found: Option<Release>,
}

impl Update {
    /// `last`: when someone last looked, in seconds since 1970.
    pub fn new(renewal: Option<Renewal>, last: u64) -> Self {
        // A clock that went back is no reason never to look again.
        let since = now().checked_sub(last).map(Duration::from_secs);
        let left = since.map_or(Duration::ZERO, |s| EVERY.saturating_sub(s));
        let after = renewal.as_ref().map_or(Duration::ZERO, |r| r.after);
        Self {
            renewal,
            looking: None,
            installing: false,
            next: Instant::now() + left.max(after),
            found: None,
        }
    }
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |s| s.as_secs())
}

impl App {
    /// A version newer than this one, if one is known.
    pub(super) fn newer(&self) -> Option<Version> {
        let newer = self.state.newer.filter(|v| *v > Version::current())?;
        // Nothing can be done about it here.
        self.update.renewal.as_ref().map(|_| newer)
    }

    /// Look for a new version if it is time to.
    pub(super) fn tick_update(&mut self) {
        if self.config.updates && Instant::now() >= self.update.next {
            self.look_for_update(Why::Daily);
        }
    }

    /// See what was last published.
    pub(super) fn look_for_update(&mut self, why: Why) {
        let Some(renewal) = &self.update.renewal else {
            if why == Why::Asked {
                self.complain("ce programme ne peut pas se mettre à jour lui-même");
            }
            return;
        };
        if why == Why::Needed && !self.config.updates {
            return;
        }
        let updates = renewal.updates.clone();
        if why == Why::Asked {
            self.say("Recherche d'une nouvelle version…");
        }
        // Someone is looking already: the answer will be for both reasons.
        let already = self.update.looking.replace(why);
        if let Some(already) = already {
            self.update.looking = Some(already.max(why));
            return;
        }
        self.update.next = Instant::now() + AGAIN;
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let found = updates.newer().map_err(|e| e.to_string());
            let _ = events.blocking_send(AppEvent::Update(UpdateEvent::Looked(found)));
        });
    }

    /// The user wants the new version, if there is one.
    pub(super) fn update(&mut self) {
        match &self.update.found {
            _ if self.update.installing => self.say("La nouvelle version arrive déjà"),
            Some(release) => self.offer_update(release.version),
            None => self.look_for_update(Why::Asked),
        }
    }

    fn offer_update(&mut self, version: Version) {
        self.question(Question {
            title: format!("Mettre Ova à jour vers la version {version} ?"),
            text: format!(
                "Vous avez la version {}. La nouvelle est reçue, vérifiée et essayée avant de \
                 prendre sa place : vous pouvez continuer pendant ce temps.",
                Version::current()
            ),
            yes: "Mettre à jour".into(),
            danger: false,
            then: Command::Install,
        });
    }

    /// Put the version found in the place of this one.
    pub(super) fn install_update(&mut self) {
        let (Some(renewal), Some(release)) = (&self.update.renewal, &self.update.found) else {
            return;
        };
        let (
            Renewal {
                updates, program, ..
            },
            release,
        ) = (renewal.clone(), release.clone());
        if std::mem::replace(&mut self.update.installing, true) {
            return;
        }
        let text = format!("Réception d'Ova {}…", release.version);
        let id = self.toast(text, false, AGAIN);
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
                match found {
                    Ok(found) => self.looked(why, found),
                    Err(e) => {
                        tracing::info!("nouvelle version : {e}");
                        if why == Why::Asked {
                            self.complain(e);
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
                        self.state.newer = None;
                        self.save_state();
                        self.offer_restart(version);
                    }
                    Err(e) => self.complain(e),
                }
            }
        }
    }

    fn looked(&mut self, why: Why, found: Option<Release>) {
        self.update.next = Instant::now() + EVERY;
        self.state.looked = now();
        let version = found.as_ref().map(|r| r.version);
        self.state.newer = version;
        self.save_state();
        self.update.found = found;
        match (version, why) {
            (Some(version), Why::Daily) => {
                let key = self.keymap.key_of(crate::keymap::Action::Palette);
                self.toast(
                    format!("Ova {version} est disponible · {key} puis « mettre à jour »"),
                    false,
                    Duration::from_secs(12),
                );
            }
            (Some(version), _) => self.offer_update(version),
            (None, Why::Asked) => self.say(format!(
                "Vous avez la dernière version : {}",
                Version::current()
            )),
            (None, _) => {}
        }
    }

    fn offer_restart(&mut self, version: Version) {
        let loss = self.would_be_lost();
        self.question(Question {
            title: format!("Ova {version} est installé"),
            text: match loss {
                Some(loss) => format!("{loss} Sinon, il servira à la prochaine ouverture."),
                None => "Redémarrer maintenant ? Vous reviendrez où vous en êtes. Sinon, il \
                         servira à la prochaine ouverture."
                    .into(),
            },
            yes: "Redémarrer".into(),
            danger: false,
            then: Command::Restart,
        });
    }

    /// Leave the place to the version just installed.
    pub(super) fn restart(&mut self) {
        if let Some(renewal) = &self.update.renewal {
            self.effects.push(Effect::Restart(renewal.program.clone()));
        }
    }
}
